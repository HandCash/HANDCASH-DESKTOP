// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Local BRC-100 HTTP bridge client for HandCash Desktop.

use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCode {
    Ok = 0,
    Error = 1,
    Usage = 2,
    AuthRequired = 3,
    BridgeUnreachable = 4,
}

#[derive(Debug)]
pub struct CliError {
    pub exit_code: ExitCode,
    pub message: String,
    pub hint: Option<String>,
}

impl CliError {
    pub fn usage(msg: impl Into<String>) -> Self {
        Self {
            exit_code: ExitCode::Usage,
            message: msg.into(),
            hint: Some("Run with --help to see usage and examples.".to_string()),
        }
    }

    pub fn runtime(msg: impl Into<String>) -> Self {
        Self {
            exit_code: ExitCode::Error,
            message: msg.into(),
            hint: None,
        }
    }

    pub fn unreachable(bridge_url: &str, detail: &str) -> Self {
        Self {
            exit_code: ExitCode::BridgeUnreachable,
            message: format!("Cannot reach HandCash Desktop bridge at {bridge_url}: {detail}"),
            hint: Some(
                "Start HandCash Desktop so its local BRC-100 bridge is listening, or override with --bridge <url>."
                    .to_string(),
            ),
        }
    }

    pub fn api(status: u16, code: Option<&str>, msg: &str) -> Self {
        let exit_code = if status == 401 || code == Some("WALLET_LOCKED") {
            ExitCode::AuthRequired
        } else {
            ExitCode::Error
        };
        let hint = match code {
            Some("WALLET_LOCKED") => Some("Unlock your wallet in HandCash Desktop and retry.".to_string()),
            Some("INVALID_ORIGIN") => Some("Pass a valid local origin via --origin http://localhost.".to_string()),
            Some("PERMISSION_DENIED" | "USER_REJECTED") => {
                Some("Approve the connection/permission prompt in HandCash Desktop and retry.".to_string())
            }
            _ => None,
        };
        let label = match code {
            Some(c) => format!("[{c}] {msg}"),
            None => format!("HTTP {status}: {msg}"),
        };
        Self {
            exit_code,
            message: label,
            hint,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BridgeClient {
    client: Client,
    base_url: String,
    origin: String,
    verbose: bool,
}

impl BridgeClient {
    pub fn new(base_url: &str, origin: &str, timeout_secs: u64, verbose: bool) -> Result<Self, CliError> {
        let client = Client::builder()
            .timeout(Duration::from_secs(timeout_secs.max(1)))
            .build()
            .map_err(|e| CliError::runtime(format!("Failed to initialize HTTP client: {e}")))?;
        Ok(Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            origin: origin.to_string(),
            verbose,
        })
    }

    pub fn call(&self, method: &str, body: Value) -> Result<Value, CliError> {
        let endpoint = method.trim_start_matches('/');
        let url = format!("{}/{}", self.base_url, endpoint);
        if self.verbose {
            eprintln!("[bridge] POST {url} (Origin: {})", self.origin);
        }
        let response = self
            .client
            .post(&url)
            .header("Origin", &self.origin)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .map_err(|e| CliError::unreachable(&self.base_url, &e.to_string()))?;

        let status = response.status().as_u16();
        let text = response
            .text()
            .map_err(|e| CliError::runtime(format!("Failed to read bridge response: {e}")))?;

        let parsed: Value = if text.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }))
        };

        let is_error_body = parsed.get("status").and_then(Value::as_str) == Some("error");
        if (200..300).contains(&status) && !is_error_body {
            return Ok(parsed);
        }

        let code = parsed
            .get("code")
            .and_then(Value::as_str)
            .or_else(|| parsed.get("error").and_then(|e| e.get("code")).and_then(Value::as_str));
        let msg = parsed
            .get("description")
            .and_then(Value::as_str)
            .or_else(|| parsed.get("message").and_then(Value::as_str))
            .or_else(|| parsed.get("error").and_then(Value::as_str))
            .or_else(|| parsed.get("error").and_then(|e| e.get("message")).and_then(Value::as_str))
            .unwrap_or("Bridge request failed");

        Err(CliError::api(status, code, msg))
    }

    pub fn health(&self) -> Result<Value, CliError> {
        self.call("health", json!({}))
    }

    pub fn get_network(&self) -> Result<Value, CliError> {
        self.call("getNetwork", json!({}))
    }

    pub fn is_authenticated(&self) -> Result<bool, CliError> {
        let v = self.call("isAuthenticated", json!({}))?;
        Ok(v.get("authenticated").and_then(Value::as_bool).unwrap_or(false))
    }

    pub fn wait_for_authentication(&self) -> Result<Value, CliError> {
        self.call("waitForAuthentication", json!({}))
    }

    pub fn get_height(&self) -> Result<Value, CliError> {
        self.call("getHeight", json!({}))
    }

    pub fn get_header_for_height(&self, height: u64) -> Result<Value, CliError> {
        self.call("getHeaderForHeight", json!({ "height": height }))
    }

    pub fn get_balance(&self) -> Result<Value, CliError> {
        self.call("getBalance", json!({}))
    }

    pub fn get_identity_key(&self) -> Result<String, CliError> {
        let v = self.call("getPublicKey", json!({ "identityKey": true }))?;
        v.get("publicKey")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .ok_or_else(|| CliError::runtime("Bridge response missing publicKey"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn spawn_mock_bridge(status: u16, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn calls_health_endpoint_successfully() {
        let url = spawn_mock_bridge(200, r#"{"ok":true,"version":"1.3.724"}"#);
        let client = BridgeClient::new(&url, "http://localhost", 5, false).unwrap();
        let res = client.health().unwrap();
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["version"], json!("1.3.724"));
    }

    #[test]
    fn maps_wallet_locked_to_auth_exit_code() {
        let url = spawn_mock_bridge(
            401,
            r#"{"code":"WALLET_LOCKED","message":"HandCash wallet is locked."}"#,
        );
        let client = BridgeClient::new(&url, "http://localhost", 5, false).unwrap();
        let err = client.get_balance().unwrap_err();
        assert_eq!(err.exit_code, ExitCode::AuthRequired);
        assert!(err.hint.is_some());
    }
}
