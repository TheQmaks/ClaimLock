use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::Instant;

use claimlock::cli;
use claimlock::engine::{CheckOptions, ClaimLockEngine, LockOptions};
use serde_json::Value;
use tempfile::TempDir;

mod support;

use support::{init_git_repo, run_cli_capture, run_git, write_file};

fn seed_polyglot_repo(root: &Path) {
    init_git_repo(root);

    write_file(root, "backend/events.py", "ORDERS_TOPIC = 'orders.v1'\n");
    write_file(
        root,
        "handler/messages_handler.py",
        "import boto3\nfrom typing import Any\n\nclass MessageHandler:\n    \"\"\"Processes order events.\"\"\"\n    def process(self, event: dict[str, Any]) -> bool:\n        \"\"\"Handle one SQS message.\"\"\"\n        client = boto3.client('sqs')\n        client.receive_message(QueueUrl='orders.v1',)\n        return True\n",
    );
    write_file(
        root,
        "web/client.ts",
        "import { send as sendMsg } from 'bus';\nexport class OrderClient {\n  submit(id: string): void {\n    sendMsg(id,);\n  }\n}\n",
    );
    write_file(
        root,
        "worker/consumer.go",
        "package worker\n\n// Must stay synced with Python backend topic.\n// claimlock: backend/events.py#ORDERS_TOPIC (value)\nconst OrdersTopic = \"orders.v1\"\n\ntype Consumer struct {\n    Queue string\n}\n\nfunc (c *Consumer) Poll(limit int) error {\n    return nil\n}\n",
    );
    write_file(
        root,
        "engine/queue.rs",
        "pub struct QueueCfg {\n    pub batch_size: usize,\n}\n\nimpl QueueCfg {\n    pub fn capacity(&self) -> usize {\n        self.batch_size\n    }\n}\n",
    );
    write_file(
        root,
        "billing/Invoice.java",
        "public class Invoice {\n    public static final String CURRENCY = \"USD\";\n    public int total(int cents) { return cents; }\n}\n",
    );
    write_file(
        root,
        "infra/config.yaml",
        "queue:\n  backend: sqs\n  retries: 3\n",
    );
    write_file(
        root,
        "package.json",
        "{\"name\": \"orders-web\", \"version\": \"1.0.0\"}\n",
    );
    write_file(
        root,
        "Cargo.toml",
        "[package]\nname = \"orders-engine\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        root,
        ".env.example",
        "SQS_QUEUE_URL=https://sqs.local/orders\n",
    );
    write_file(
        root,
        "Dockerfile",
        "FROM rust:1.85-slim\nCMD [\"worker\"]\n",
    );
    seed_polyglot_docs(root);
}

fn seed_polyglot_docs(root: &Path) {
    write_file(
        root,
        "docs/features.md",
        concat!(
            "# Features\n\n",
            "Message processing relies on AWS SQS. <!-- claimlock: handler/messages_handler.py#MessageHandler.process (deps) -->\n\n",
            "Web client calls bus.send. <!-- claimlock: web/client.ts#OrderClient.submit (deps) -->\n\n",
            "Go worker polls batches via Consumer.Poll. <!-- claimlock: worker/consumer.go#Consumer.Poll (signature) -->\n\n",
            "Rust engine exposes QueueCfg.capacity. <!-- claimlock: engine/queue.rs#QueueCfg.capacity (signature) -->\n\n",
            "Billing currency is USD. <!-- claimlock: billing/Invoice.java#Invoice.CURRENCY (value) -->\n",
        ),
    );
    write_file(
        root,
        "docs/architecture.md",
        concat!(
            "# Architecture\n\n",
            "## Queue Backend\n\n",
            "Queue backend is configured as sqs. <!-- claimlock: infra/config.yaml#queue.backend -->\n",
            "Orders topic is orders.v1. <!-- claimlock: backend/events.py#ORDERS_TOPIC (value) -->\n",
            "Web package is orders-web. <!-- claimlock: package.json#name -->\n",
            "Engine crate is orders-engine. <!-- claimlock: Cargo.toml#package.name -->\n",
            "Env defines SQS_QUEUE_URL. <!-- claimlock: .env.example#SQS_QUEUE_URL -->\n",
            "Container image is built via Dockerfile. <!-- claimlock: Dockerfile (exists) -->\n",
        ),
    );
    write_file(
        root,
        "AGENTS.md",
        "Always check Queue Backend architecture before editing messaging. <!-- claimlock: docs/architecture.md#queue-backend (exists) -->\n",
    );
}

fn apply_cosmetic_refactor(root: &Path) {
    // Python: alias boto3, double quotes, changed docstrings, renamed local variable, no trailing comma, CRLF
    write_file(
        root,
        "handler/messages_handler.py",
        "import boto3 as b3\r\nfrom typing import Any\r\n\r\nclass MessageHandler:\r\n    \"\"\"Updated class doc.\"\"\"\r\n    def process(self, event: dict[str, Any]) -> bool:\r\n        \"\"\"Updated method doc.\"\"\"\r\n        sqs_client = b3.client(\"sqs\")\r\n        sqs_client.receive_message(QueueUrl=\"orders.v1\")\r\n        return True\r\n",
    );
    // TS: drop semicolons, double quotes, drop trailing comma, un-alias import
    write_file(
        root,
        "web/client.ts",
        "import { send } from \"bus\"\nexport class OrderClient {\n  submit(id: string): void {\n    send(id)\n  }\n}\n",
    );
    // YAML: reorder keys and add comments
    write_file(
        root,
        "infra/config.yaml",
        "# Queue configuration\nqueue:\n  retries: 3\n  backend: sqs\n",
    );
}

fn apply_semantic_refactor(root: &Path) {
    write_file(root, "backend/events.py", "ORDERS_TOPIC = 'orders.v2'\n");
    write_file(
        root,
        "handler/messages_handler.py",
        "from aiokafka import AIOKafkaConsumer\nfrom typing import Any\n\nclass MessageHandler:\n    def process(self, event: dict[str, Any]) -> bool:\n        consumer = AIOKafkaConsumer('orders.v2')\n        consumer.getmany()\n        return True\n",
    );
    write_file(
        root,
        "worker/consumer.go",
        "package worker\n\n// Must stay synced with Python backend topic.\n// claimlock: backend/events.py#ORDERS_TOPIC (value)\nconst OrdersTopic = \"orders.v1\"\n\ntype Consumer struct {\n    Queue string\n}\n\nfunc (c *Consumer) Poll(limit int, timeoutMs int) error {\n    return nil\n}\n",
    );
}

#[test]
fn test_e2e_polyglot_agent_workflow() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    seed_polyglot_repo(root);

    // 1. init with embedded agent skill
    let (code, _, _) =
        run_cli_capture(root, &["init", "--agent-skill", ".agents/skills/claimlock"]);
    assert_eq!(code, 0);
    assert!(root.join(".agents/skills/claimlock/SKILL.md").is_file());

    // 2. check fails with UNLOCKED
    let (code, _, _) = run_cli_capture(root, &["check"]);
    assert_eq!(code, 1);

    // 3. lock -> check passes (13 polyglot bindings)
    let (code, _, _) = run_cli_capture(root, &["lock"]);
    assert_eq!(code, 0);
    let (code, out, _) = run_cli_capture(root, &["check", "--format", "json"]);
    assert_eq!(code, 0);
    let clean_json: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(clean_json["ok_count"], 13);

    // 4. Cosmetic refactor must produce ZERO false positives
    apply_cosmetic_refactor(root);
    let (code, _, _) = run_cli_capture(root, &["check"]);
    assert_eq!(code, 0);

    // 5. Semantic refactor triggers STALE across Python, Go, and Markdown
    apply_semantic_refactor(root);
    assert_semantic_drift_and_confirm(root);

    // 10. Git --changed-only and --base HEAD~1 verification
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "baseline"]);

    write_file(root, "backend/events.py", "ORDERS_TOPIC = 'orders.v3'\n");
    let (code, _, _) = run_cli_capture(root, &["check", "--changed-only"]);
    assert_eq!(code, 1);

    run_git(root, &["add", "backend/events.py"]);
    run_git(root, &["commit", "-m", "bump topic without updating docs"]);
    let (code, _, _) = run_cli_capture(root, &["check", "--base", "HEAD~1"]);
    assert_eq!(code, 1);
}

fn assert_semantic_drift_and_confirm(root: &Path) {
    // 6. Reverse lookup finds both Go comment and Markdown doc as STALE
    let (code, out, _) = run_cli_capture(
        root,
        &["refs", "backend/events.py#ORDERS_TOPIC", "--format", "json"],
    );
    assert_eq!(code, 0);
    let refs_json: Value = serde_json::from_str(&out).unwrap();
    let refs_arr = refs_json.as_array().unwrap();
    assert_eq!(refs_arr.len(), 2);
    assert!(refs_arr.iter().all(|r| r["status"] == "STALE"));
    assert!(refs_arr.iter().any(|r| r["source"] == "worker/consumer.go"));
    assert!(
        refs_arr
            .iter()
            .any(|r| r["source"] == "docs/architecture.md")
    );

    // 7. check --format json reports exact STALE issues with diffs
    let (code, out, _) = run_cli_capture(root, &["check", "--format", "json"]);
    assert_eq!(code, 1);
    let drift_json: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(drift_json["issues"].as_array().unwrap().len(), 4);
    assert!(
        drift_json["issues"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["kind"] == "STALE" && i["diff"].is_string())
    );

    // 8. Anti-rubber-stamp: lock MUST NOT overwrite STALE bindings
    let lock_before = fs::read_to_string(root.join("claimlock.lock")).unwrap();
    let (code, _, err) = run_cli_capture(root, &["lock"]);
    assert_eq!(code, 0);
    assert!(err.contains("STALE"));
    assert_eq!(
        fs::read_to_string(root.join("claimlock.lock")).unwrap(),
        lock_before
    );
    let (code, _, _) = run_cli_capture(root, &["check"]);
    assert_eq!(code, 1);

    // 9. Confirm docs/features.md then confirm --all -> check passes
    let (code, out, _) = run_cli_capture(root, &["confirm", "docs/features.md"]);
    assert_eq!(code, 0);
    assert!(out.contains("aiokafka"));
    let (code, _, _) = run_cli_capture(root, &["confirm", "--all"]);
    assert_eq!(code, 0);
    let (code, _, _) = run_cli_capture(root, &["check"]);
    assert_eq!(code, 0);
}

fn seed_200_binding_repo(root: &Path) {
    let mut doc = String::from("# Performance Benchmark\n\n");

    for idx in 0..40 {
        let py_rel = format!("services/svc_{idx}.py");
        let mut py_src = String::from("import os\n\n");
        for sym in 0..5 {
            write!(
                py_src,
                "CONST_{sym} = 'val_{idx}_{sym}'\ndef fn_{sym}(x: int) -> int:\n    return x + {sym}\n\n"
            )
            .unwrap();
            let slice = if sym % 2 == 0 { "value" } else { "signature" };
            let target = if sym % 2 == 0 {
                format!("{py_rel}#CONST_{sym}")
            } else {
                format!("{py_rel}#fn_{sym}")
            };
            writeln!(
                doc,
                "- Fact {idx}-{sym}. <!-- claimlock: {target} ({slice}) -->"
            )
            .unwrap();
        }
        write_file(root, &py_rel, &py_src);
    }
    write_file(root, "docs/bench.md", &doc);
}

#[test]
fn test_e2e_200_bindings_functional() {
    // Arrange: 40 polyglot source files x 5 symbols = 200 bindings
    let dir = TempDir::new().unwrap();
    seed_200_binding_repo(dir.path());

    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    let lock_rep = engine
        .lock(&LockOptions {
            prune: true,
            ..LockOptions::default()
        })
        .unwrap();
    assert_eq!(lock_rep.added.len(), 200);

    // Act
    let report = engine.check(&CheckOptions::default()).unwrap();

    // Assert
    assert!(!report.failed);
    assert_eq!(report.ok_count, 200);
}

#[test]
#[ignore = "release-mode performance budget; run with cargo test --release -- --ignored"]
fn test_e2e_performance_200_bindings_under_500ms() {
    // Arrange: 40 polyglot source files x 5 symbols = 200 bindings
    let dir = TempDir::new().unwrap();
    seed_200_binding_repo(dir.path());

    let engine = ClaimLockEngine::new(dir.path().to_path_buf());
    let lock_rep = engine
        .lock(&LockOptions {
            prune: true,
            ..LockOptions::default()
        })
        .unwrap();
    assert_eq!(lock_rep.added.len(), 200);

    // Act: time full check across 200 bindings
    let start = Instant::now();
    let report = engine.check(&CheckOptions::default()).unwrap();
    let elapsed = start.elapsed();

    // Assert
    assert!(!report.failed);
    assert_eq!(report.ok_count, 200);
    assert!(
        elapsed.as_millis() < 500,
        "200-binding check took {}ms (budget < 500ms)",
        elapsed.as_millis()
    );
}
