//! JSON calls to the overlay APIs. The curl config travels on stdin so
//! authorization headers and request bodies stay out of process arguments.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::Value;

pub(super) fn quoted(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t")
    )
}

/// Credentials travel in these calls: `https`, or `http` to the local host.
pub(super) fn transport_allowed(url: &str) -> bool {
    if url.starts_with("https://") {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    ["127.0.0.1", "localhost", "[::1]"].iter().any(|host| {
        rest.strip_prefix(host)
            .is_some_and(|tail| tail.is_empty() || tail.starts_with([':', '/']))
    })
}

pub(super) fn json_request(
    method: &str,
    url: &str,
    headers: &[&str],
    body: Option<&str>,
) -> Result<Value, String> {
    let label = format!("HTTP {method}");
    if !transport_allowed(url) {
        return Err(format!("{label}: refusing a non-HTTPS URL"));
    }
    let config = (|| -> std::io::Result<Vec<u8>> {
        let mut config = Vec::new();
        writeln!(config, "url = {}", quoted(url))?;
        writeln!(config, "request = {}", quoted(method))?;
        for header in headers {
            writeln!(config, "header = {}", quoted(header))?;
        }
        if let Some(body) = body {
            writeln!(config, "data-raw = {}", quoted(body))?;
        }
        Ok(config)
    })()
    .map_err(|error| format!("{label}: {error}"))?;
    let mut child = Command::new("curl")
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--connect-timeout",
            "5",
            "--max-time",
            "30",
            "--proto",
            "=https,http",
            "--proto-redir",
            "=https",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("{label}: {error}"))?;
    if let Some(mut stdin) = child.stdin.take()
        && let Err(error) = stdin.write_all(&config)
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("{label}: {error}"));
    }
    let result = child
        .wait_with_output()
        .map_err(|error| format!("{label}: {error}"))?;
    if !result.status.success() {
        return Err(format!("{label}: curl {}", result.status));
    }
    if result.stdout.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&result.stdout).map_err(|_| format!("{label}: invalid JSON response"))
}

#[cfg(test)]
mod tests {
    use super::transport_allowed;

    #[test]
    fn plain_http_is_only_for_the_local_host() {
        assert!(transport_allowed("https://api.example.com/v1"));
        assert!(transport_allowed("http://127.0.0.1:8080/x"));
        assert!(transport_allowed("http://localhost/x"));
        assert!(transport_allowed("http://[::1]:1/"));
        assert!(!transport_allowed("http://api.example.com/v1"));
        assert!(!transport_allowed("http://127.0.0.1.example.com/"));
        assert!(!transport_allowed("http://localhost@example.com/"));
        assert!(!transport_allowed("ftp://localhost/"));
    }
}
