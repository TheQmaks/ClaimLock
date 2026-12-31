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

#[test]
fn test_rust_lazy_member_prefix_errors_avoid_arc_pointer_reuse_aba() {
    // Arrange: valid attributed field + broken attributed field queried in both orders on the
    // same `ParsedSource` so allocator reuse of ephemeral `Arc<[NodeLocator]>` cannot poison cache.
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("aba.rs"),
        concat!(
            "pub struct Config {\n",
            "    #[serde(default = \"a\")]\n",
            "    pub ok_field: u64,\n",
            "    #[cfg(]\n",
            "    pub bad_field: u32,\n",
            "}\n",
        ),
    )
    .unwrap();

    // Order 1: ok_field -> bad_field
    let mut reg1 = ExtractorRegistry::new();
    let ok1 = reg1
        .extract(
            dir.path(),
            "aba.rs",
            Some("Config.ok_field"),
            SliceKind::Body,
        )
        .unwrap();
    let ok1_colon = reg1
        .extract(
            dir.path(),
            "aba.rs",
            Some("Config::ok_field"),
            SliceKind::Body,
        )
        .unwrap();
    let bad1 = reg1
        .extract(
            dir.path(),
            "aba.rs",
            Some("Config.bad_field"),
            SliceKind::Body,
        )
        .unwrap_err();
    assert_eq!(ok1.sig, ok1_colon.sig);
    assert!(matches!(
        bad1,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));

    // Order 2: bad_field -> ok_field
    let mut reg2 = ExtractorRegistry::new();
    let bad2 = reg2
        .extract(
            dir.path(),
            "aba.rs",
            Some("Config.bad_field"),
            SliceKind::Body,
        )
        .unwrap_err();
    let ok2 = reg2
        .extract(
            dir.path(),
            "aba.rs",
            Some("Config.ok_field"),
            SliceKind::Body,
        )
        .unwrap();
    assert!(matches!(
        bad2,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    assert_eq!(ok2.sig, ok1.sig);
}

#[test]
fn test_ts_wrapped_callables_and_overloaded_interface_method_params() {
    // Arrange
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("wrapped.ts"),
        concat!(
            "export const retry = ((attempts = 3) => attempts) as (n?: number) => number;\n",
            "export const clamp = ((max = 10) => max) satisfies (n?: number) => number;\n",
            "export const castFn = <((n?: number) => number)>((limit = 7) => limit);\n",
            "export declare function fetchItem(url: string, retries?: number): void;\n",
            "export declare function fetchItem(opts: { timeout: number }): void;\n",
            "export interface Client {\n",
            "  request(url: string, retries?: number): void;\n",
            "  request(opts: { timeout: number }): void;\n",
            "}\n",
        ),
    )
    .unwrap();
    let mut reg = ExtractorRegistry::new();
    let mut ex = |sel: &str, sl: SliceKind| {
        reg.extract(dir.path(), "wrapped.ts", Some(sel), sl)
            .unwrap()
    };

    // Act & Assert
    assert_eq!(
        ex("retry.attempts", SliceKind::Value).snapshot.as_deref(),
        Some("3")
    );
    assert_eq!(
        ex("clamp.max", SliceKind::Value).snapshot.as_deref(),
        Some("10")
    );
    assert_eq!(
        ex("castFn.limit", SliceKind::Value).snapshot.as_deref(),
        Some("7")
    );
    assert!(
        ex("fetchItem.retries", SliceKind::Signature)
            .snapshot
            .as_deref()
            .unwrap()
            .contains("retries?: number")
    );
    assert!(
        ex("Client.request.retries", SliceKind::Signature)
            .snapshot
            .as_deref()
            .unwrap()
            .contains("retries?: number")
    );
    assert_eq!(
        ex("Client.request.opts", SliceKind::Exists).canonical,
        "exists"
    );
}
