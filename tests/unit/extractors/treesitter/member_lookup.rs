use std::fs;

use tempfile::TempDir;

use crate::errors::ClaimLockError;
use crate::extractors::ExtractorRegistry;
use crate::models::{IssueKind, SliceKind};

#[test]
fn test_rust_struct_fields_lazy_selectors_and_method_precedence() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("cfg.rs"),
        concat!(
            "pub struct Config {\n",
            "    #[serde(default = \"default_timeout\")]\n",
            "    pub timeout_ms: u64,\n",
            "    pub host: String,\n",
            "}\n",
            "impl Config {\n",
            "    pub fn host(&self) -> &str { &self.host }\n",
            "}\n",
            "pub mod nested {\n",
            "    pub struct Inner { pub limit: usize }\n",
            "}\n",
        ),
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act & Assert: struct fields via `.` and `::` include attributes
    let f_dot = reg
        .extract(
            dir.path(),
            "cfg.rs",
            Some("Config.timeout_ms"),
            SliceKind::Signature,
        )
        .unwrap();
    let f_colon = reg
        .extract(
            dir.path(),
            "cfg.rs",
            Some("Config::timeout_ms"),
            SliceKind::Signature,
        )
        .unwrap();
    assert_eq!(f_dot.sig, f_colon.sig);
    let snap = f_dot.snapshot.as_deref().unwrap();
    assert!(snap.contains("serde(default"));
    assert!(snap.contains("pub timeout_ms: u64"));

    // Existing inherent method `Config.host` keeps precedence over field lookup
    let method = reg
        .extract(dir.path(), "cfg.rs", Some("Config.host"), SliceKind::Body)
        .unwrap();
    assert!(method.snapshot.as_deref().unwrap().contains("pub fn host"));

    // Nested module struct field resolves with `::`
    let nested = reg
        .extract(
            dir.path(),
            "cfg.rs",
            Some("nested::Inner::limit"),
            SliceKind::Exists,
        )
        .unwrap();
    assert_eq!(nested.canonical, "exists");
}

#[test]
fn test_rust_enum_variants_lazy_selectors_and_discriminants() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("status.rs"),
        concat!(
            "#[repr(u16)]\n",
            "pub enum Status {\n",
            "    #[serde(rename = \"ok\")]\n",
            "    Ok = 200,\n",
            "    Retry(u32),\n",
            "}\n",
        ),
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act & Assert
    let ok_val = reg
        .extract(
            dir.path(),
            "status.rs",
            Some("Status::Ok"),
            SliceKind::Value,
        )
        .unwrap();
    assert_eq!(ok_val.snapshot.as_deref(), Some("200"));
    let ok_body = reg
        .extract(dir.path(), "status.rs", Some("Status.Ok"), SliceKind::Body)
        .unwrap();
    assert!(ok_body.snapshot.as_deref().unwrap().contains("rename"));
    let retry_sig = reg
        .extract(
            dir.path(),
            "status.rs",
            Some("Status::Retry"),
            SliceKind::Signature,
        )
        .unwrap();
    assert_eq!(retry_sig.snapshot.as_deref(), Some("Retry(u32)"));
    let retry_val_err = reg
        .extract(
            dir.path(),
            "status.rs",
            Some("Status::Retry"),
            SliceKind::Value,
        )
        .unwrap_err();
    assert!(matches!(
        retry_val_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
}

#[test]
fn test_go_struct_fields_named_grouped_tagged_and_embedded() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("server.go"),
        concat!(
            "package server\n",
            "import \"net/http\"\n",
            "type Config struct {\n",
            "    Host, Port string\n",
            "    Timeout int `json:\"timeout\"`\n",
            "    *http.Client\n",
            "    Logger\n",
            "}\n",
            "func (c *Config) Port() string { return c.Port }\n",
        ),
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act & Assert
    let timeout = reg
        .extract(
            dir.path(),
            "server.go",
            Some("Config.Timeout"),
            SliceKind::Signature,
        )
        .unwrap();
    assert!(
        timeout
            .snapshot
            .as_deref()
            .unwrap()
            .contains("json:\"timeout\"")
    );

    let host = reg
        .extract(
            dir.path(),
            "server.go",
            Some("Config.Host"),
            SliceKind::Body,
        )
        .unwrap();
    assert!(
        host.snapshot
            .as_deref()
            .unwrap()
            .contains("Host, Port string")
    );

    // Embedded pointer qualified type & bare embedded type
    let client = reg
        .extract(
            dir.path(),
            "server.go",
            Some("Config.Client"),
            SliceKind::Signature,
        )
        .unwrap();
    assert_eq!(client.snapshot.as_deref(), Some("*http.Client"));
    let logger = reg
        .extract(
            dir.path(),
            "server.go",
            Some("Config.Logger"),
            SliceKind::Exists,
        )
        .unwrap();
    assert_eq!(logger.canonical, "exists");

    // Existing method keeps precedence over struct field of the same name
    let port_method = reg
        .extract(
            dir.path(),
            "server.go",
            Some("Config.Port"),
            SliceKind::Body,
        )
        .unwrap();
    assert!(
        port_method
            .snapshot
            .as_deref()
            .unwrap()
            .contains("func (c *Config) Port")
    );
}

#[test]
fn test_ts_function_method_and_destructured_param_selectors() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("client.ts"),
        concat!(
            "export function formatPath(\n",
            "  input: string,\n",
            "  { separator = ':', strict, maxDepth: depth = 5 }: FormatOpts = {},\n",
            "  ...extra: string[]\n",
            "): string {\n",
            "  return input;\n",
            "}\n",
            "export const retry = (attempts = 3) => attempts;\n",
            "export class Client {\n",
            "  request(url: string, timeout: number = 3000): void {}\n",
            "}\n",
        ),
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act & Assert
    let mut ex =
        |sel: &str, sl: SliceKind| reg.extract(dir.path(), "client.ts", Some(sel), sl).unwrap();
    assert_eq!(
        ex("formatPath.separator", SliceKind::Value)
            .snapshot
            .as_deref(),
        Some("':'")
    );
    assert_eq!(
        ex("formatPath.maxDepth", SliceKind::Value)
            .snapshot
            .as_deref(),
        Some("5")
    );
    assert_eq!(
        ex("formatPath.strict", SliceKind::Exists).canonical,
        "exists"
    );
    assert!(
        ex("formatPath.extra", SliceKind::Signature)
            .snapshot
            .as_deref()
            .unwrap()
            .contains("...extra")
    );
    assert_eq!(
        ex("retry.attempts", SliceKind::Value).snapshot.as_deref(),
        Some("3")
    );
    assert_eq!(
        ex("Client.request.timeout", SliceKind::Value)
            .snapshot
            .as_deref(),
        Some("3000")
    );
}

#[test]
fn test_js_param_selectors_and_missing_param_error() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("util.js"),
        concat!(
            "export function run(name, { retries = 2 } = {}) { return name; }\n",
            "export const identity = x => x;\n",
        ),
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();

    // Act & Assert
    assert_eq!(
        reg.extract(dir.path(), "util.js", Some("run.retries"), SliceKind::Value)
            .unwrap()
            .snapshot
            .as_deref(),
        Some("2")
    );
    assert_eq!(
        reg.extract(dir.path(), "util.js", Some("identity.x"), SliceKind::Exists)
            .unwrap()
            .canonical,
        "exists"
    );
    let missing = reg
        .extract(
            dir.path(),
            "util.js",
            Some("run.nonexistent"),
            SliceKind::Exists,
        )
        .unwrap_err();
    assert!(matches!(
        missing,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}
