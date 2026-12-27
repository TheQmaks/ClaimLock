use std::fs;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;

use tempfile::TempDir;

use super::*;
use crate::extractors::format_target_label;
use crate::extractors::languages::{language_for_path, parse_source};
use crate::extractors::tests::read_utf8_normalized;

pub(super) fn extract_from_tree(
    lang_id: LanguageId,
    source: &str,
    tree: &tree_sitter::Tree,
    selector: Option<&str>,
    slice_kind: SliceKind,
    target_label: &str,
) -> Result<EvidenceResult, ClaimLockError> {
    let parsed = ParsedSource::new(lang_id, source.to_owned(), tree.clone());
    extract_from_tree_cached(&parsed, selector, slice_kind, target_label)
}

pub(super) struct TreeSitterExtractor;

impl TreeSitterExtractor {
    #[allow(clippy::unused_self)]
    pub(super) fn extract(
        &self,
        file_path: &Path,
        rel_path: &str,
        selector: Option<&str>,
        slice_kind: SliceKind,
    ) -> Result<EvidenceResult, ClaimLockError> {
        let target_label = format_target_label(rel_path, selector);
        let lang_id = language_for_path(rel_path).ok_or_else(|| {
            ClaimLockError::broken_target(
                target_label.clone(),
                format!("no tree-sitter grammar registered for '{rel_path}'"),
            )
        })?;
        let source = read_utf8_normalized(file_path, &target_label)?;
        let tree = parse_source(lang_id, &source)?;
        let parsed = ParsedSource::new(lang_id, source, tree);
        extract_from_tree_cached(&parsed, selector, slice_kind, &target_label)
    }
}

pub(super) fn extract_ok(
    path: &Path,
    rel: &str,
    sel: Option<&str>,
    slice: SliceKind,
) -> EvidenceResult {
    TreeSitterExtractor.extract(path, rel, sel, slice).unwrap()
}

fn write_python_handler_fixtures(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let py_a = dir.join("handler_a.py");
    let py_b = dir.join("handler_b.py");
    let py_kafka = dir.join("handler_kafka.py");
    fs::write(
        &py_a,
        "import boto3\nfrom typing import Any\n\nORDERS_TOPIC = 'orders.v1'\n\nclass MessageHandler:\n    \"\"\"Handles incoming messages.\"\"\"\n    @staticmethod\n    def process(event: dict[str, Any]) -> bool:\n        \"\"\"Process one event.\"\"\"\n        # old comment\n        client = boto3.client('sqs')\n        client.receive_message(QueueUrl=ORDERS_TOPIC,)\n        return True\n",
    )
    .unwrap();
    fs::write(
        &py_b,
        "import boto3 as b3\r\nfrom typing import Any\r\n\r\nORDERS_TOPIC = \"orders.v1\"\r\n\r\nclass MessageHandler:\r\n    \"\"\"Updated docstring.\"\"\"\r\n    @staticmethod\r\n    def process(event: dict[str, Any]) -> bool:\r\n        \"\"\"New docstring.\"\"\"\r\n        sqs_client = b3.client(\"sqs\")\r\n        sqs_client.receive_message(QueueUrl=ORDERS_TOPIC)\r\n        return True\r\n",
    )
    .unwrap();
    fs::write(
        &py_kafka,
        "from aiokafka import AIOKafkaConsumer\nfrom typing import Any\n\nORDERS_TOPIC = \"orders.v2\"\n\nclass MessageHandler:\n    @staticmethod\n    def process(event: dict[str, Any]) -> bool:\n        consumer = AIOKafkaConsumer(ORDERS_TOPIC)\n        consumer.getmany()\n        return True\r\n",
    )
    .unwrap();
    (py_a, py_b, py_kafka)
}

#[test]
fn test_python_slices_formatter_invariance_and_deps_canonicalization() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let (py_a, py_b, py_kafka) = write_python_handler_fixtures(dir.path());

    // Act
    let val_a = extract_ok(
        &py_a,
        "handler_a.py",
        Some("ORDERS_TOPIC"),
        SliceKind::Value,
    );
    let val_b = extract_ok(
        &py_b,
        "handler_b.py",
        Some("ORDERS_TOPIC"),
        SliceKind::Value,
    );
    let val_k = extract_ok(
        &py_kafka,
        "handler_kafka.py",
        Some("ORDERS_TOPIC"),
        SliceKind::Value,
    );
    let sig_a = extract_ok(
        &py_a,
        "handler_a.py",
        Some("MessageHandler.process"),
        SliceKind::Signature,
    );
    let sig_k = extract_ok(
        &py_kafka,
        "handler_kafka.py",
        Some("MessageHandler.process"),
        SliceKind::Signature,
    );
    let deps_a = extract_ok(
        &py_a,
        "handler_a.py",
        Some("MessageHandler.process"),
        SliceKind::Deps,
    );
    let deps_b = extract_ok(
        &py_b,
        "handler_b.py",
        Some("MessageHandler.process"),
        SliceKind::Deps,
    );
    let deps_k = extract_ok(
        &py_kafka,
        "handler_kafka.py",
        Some("MessageHandler.process"),
        SliceKind::Deps,
    );
    let file_deps_a = extract_ok(&py_a, "handler_a.py", None, SliceKind::Deps);
    let body_a = extract_ok(&py_a, "handler_a.py", Some("ORDERS_TOPIC"), SliceKind::Body);
    let body_b = extract_ok(&py_b, "handler_b.py", Some("ORDERS_TOPIC"), SliceKind::Body);

    // Assert
    assert_eq!(val_a.sig, val_b.sig);
    assert_ne!(val_a.sig, val_k.sig);
    assert_eq!(sig_a.sig, sig_k.sig);
    assert_eq!(deps_a.sig, deps_b.sig);
    assert_ne!(deps_a.sig, deps_k.sig);
    assert_eq!(
        deps_a.canonical,
        "call:*.receive_message\ncall:boto3.client\nimport:boto3\nimport:typing.Any"
    );
    assert_eq!(file_deps_a.canonical, "import:boto3\nimport:typing.Any");
    assert_eq!(body_a.sig, body_b.sig);
}

fn write_ts_client_fixtures(dir: &Path) -> (PathBuf, PathBuf) {
    let ts1 = dir.join("client1.ts");
    let ts2 = dir.join("client2.ts");
    fs::write(
        &ts1,
        "import { send as sendMsg } from 'bus';\nimport type { Order } from './types';\nexport interface ClientContract {\n  submit(order: Order): Promise<void>;\n}\nexport type Region = 'us-east-1' | 'eu-west-1';\nexport const API_VERSION = 'v1';\nexport class OrderClient {\n  /** Submit order */\n  submit(order: Order): Promise<void> {\n    return sendMsg(order,);\n  }\n  /** Health check */\n  ping(): string {\n    return format('ok',);\n  }\n}\n",
    )
    .unwrap();
    fs::write(
        &ts2,
        "import { send } from \"bus\"\nimport type { Order } from \"./types\"\nexport interface ClientContract {\n  submit(order: Order): Promise<void>\n}\nexport type Region = \"us-east-1\" | \"eu-west-1\"\nexport const API_VERSION = \"v1\"\nexport class OrderClient {\n  submit(order: Order): Promise<void> {\n    return send(order)\n  }\n  ping(): string {\n    return format(\"ok\")\n  }\n}\n",
    )
    .unwrap();
    (ts1, ts2)
}

#[test]
fn test_typescript_and_javascript_extractors() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let (ts1, ts2) = write_ts_client_fixtures(dir.path());
    let js_f = dir.path().join("util.js");
    fs::write(
        &js_f,
        "export const add = (a, b) => {\n  return a + b;\n};\n",
    )
    .unwrap();

    // Act
    let val1 = extract_ok(&ts1, "client1.ts", Some("API_VERSION"), SliceKind::Value);
    let val2 = extract_ok(&ts2, "client2.ts", Some("API_VERSION"), SliceKind::Value);
    let region1 = extract_ok(&ts1, "client1.ts", Some("Region"), SliceKind::Value);
    let region2 = extract_ok(&ts2, "client2.ts", Some("Region"), SliceKind::Value);
    let iface1 = extract_ok(
        &ts1,
        "client1.ts",
        Some("ClientContract"),
        SliceKind::Signature,
    );
    let iface2 = extract_ok(
        &ts2,
        "client2.ts",
        Some("ClientContract"),
        SliceKind::Signature,
    );
    let ping1 = extract_ok(
        &ts1,
        "client1.ts",
        Some("OrderClient.ping"),
        SliceKind::Body,
    );
    let ping2 = extract_ok(
        &ts2,
        "client2.ts",
        Some("OrderClient.ping"),
        SliceKind::Body,
    );
    let sub1 = extract_ok(
        &ts1,
        "client1.ts",
        Some("OrderClient.submit"),
        SliceKind::Body,
    );
    let sub2 = extract_ok(
        &ts2,
        "client2.ts",
        Some("OrderClient.submit"),
        SliceKind::Body,
    );
    let deps1 = extract_ok(
        &ts1,
        "client1.ts",
        Some("OrderClient.submit"),
        SliceKind::Deps,
    );
    let deps2 = extract_ok(
        &ts2,
        "client2.ts",
        Some("OrderClient.submit"),
        SliceKind::Deps,
    );
    let add_sig = extract_ok(&js_f, "util.js", Some("add"), SliceKind::Signature);

    // Assert
    assert_eq!(val1.sig, val2.sig);
    assert_eq!(region1.sig, region2.sig);
    assert_eq!(iface1.sig, iface2.sig);
    assert_eq!(ping1.sig, ping2.sig);
    assert_ne!(sub1.sig, sub2.sig);
    assert_eq!(deps1.sig, deps2.sig);
    assert_eq!(
        deps1.canonical,
        "call:bus.send\nimport:./types.Order\nimport:bus.send"
    );
    assert!(
        add_sig
            .snapshot
            .as_deref()
            .unwrap()
            .contains("add = (a, b) =>")
    );
}

#[test]
fn test_go_single_node_struct_receiver_methods_grouped_const_and_deps() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let go_f = dir.path().join("consumer.go");
    fs::write(
        &go_f,
        concat!(
            "package worker\n\n",
            "import (\n",
            "    mq \"example.com/sqs\"\n",
            ")\n\n",
            "const (\n",
            "    TopicName = \"orders.v1\"\n",
            ")\n\n",
            "type Handler struct {\n",
            "    Queue string\n",
            "}\n\n",
            "func (h *Handler) Handle(msg string) error {\n",
            "    mq.Ack(msg)\n",
            "    return nil\n",
            "}\n",
        ),
    )
    .unwrap();
    let ext = TreeSitterExtractor;

    // Act
    let topic = ext
        .extract(&go_f, "consumer.go", Some("TopicName"), SliceKind::Value)
        .unwrap();
    let st_sig = ext
        .extract(&go_f, "consumer.go", Some("Handler"), SliceKind::Signature)
        .unwrap();
    let m_sig = ext
        .extract(
            &go_f,
            "consumer.go",
            Some("Handler.Handle"),
            SliceKind::Signature,
        )
        .unwrap();
    let m_deps = ext
        .extract(
            &go_f,
            "consumer.go",
            Some("Handler.Handle"),
            SliceKind::Deps,
        )
        .unwrap();

    // Assert
    assert!(topic.snapshot.as_deref().unwrap().contains("orders.v1"));
    assert!(st_sig.snapshot.as_deref().unwrap().contains("Queue string"));
    assert!(!st_sig.snapshot.as_deref().unwrap().contains("Handle("));
    assert!(
        m_sig
            .snapshot
            .as_deref()
            .unwrap()
            .contains("Handle(msg string) error")
    );
    assert_eq!(
        m_deps.canonical,
        "call:example.com/sqs.Ack\nimport:example.com/sqs"
    );
}

#[test]
fn test_rust_struct_inherent_impl_trait_impl_const_and_deps() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let rs_f = dir.path().join("queue.rs");
    fs::write(
        &rs_f,
        concat!(
            "use std::fmt::{self, Display as FmtDisplay};\n\n",
            "pub const MAX_BATCH: usize = 10;\n\n",
            "pub struct QueueConfig {\n",
            "    pub name: String,\n",
            "}\n\n",
            "impl QueueConfig {\n",
            "    pub fn poll(&self) -> usize {\n",
            "        self.helper();\n",
            "        MAX_BATCH\n",
            "    }\n",
            "    fn helper(&self) {}\n",
            "}\n\n",
            "impl FmtDisplay for QueueConfig {\n",
            "    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {\n",
            "        f.write_str(&self.name)\n",
            "    }\n",
            "}\n",
        ),
    )
    .unwrap();
    let ext = TreeSitterExtractor;

    // Act
    let max_b = ext
        .extract(&rs_f, "queue.rs", Some("MAX_BATCH"), SliceKind::Value)
        .unwrap();
    let st = ext
        .extract(&rs_f, "queue.rs", Some("QueueConfig"), SliceKind::Signature)
        .unwrap();
    let poll_sig = ext
        .extract(
            &rs_f,
            "queue.rs",
            Some("QueueConfig.poll"),
            SliceKind::Signature,
        )
        .unwrap();
    let poll_deps = ext
        .extract(&rs_f, "queue.rs", Some("QueueConfig.poll"), SliceKind::Deps)
        .unwrap();
    let trait_sig = ext
        .extract(
            &rs_f,
            "queue.rs",
            Some("QueueConfig::FmtDisplay.fmt"),
            SliceKind::Signature,
        )
        .unwrap();

    // Assert
    assert_eq!(max_b.snapshot.as_deref(), Some("10"));
    assert!(st.snapshot.as_deref().unwrap().contains("pub name: String"));
    assert!(!st.snapshot.as_deref().unwrap().contains("fn poll"));
    assert!(
        poll_sig
            .snapshot
            .as_deref()
            .unwrap()
            .contains("pub fn poll(&self) -> usize")
    );
    assert_eq!(poll_deps.canonical, "call:self.helper");
    assert!(trait_sig.snapshot.as_deref().unwrap().contains("fn fmt("));
}

#[test]
fn test_java_extractor_and_overload_ambiguity() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("Invoice.java");
    fs::write(
        &java_f,
        "import com.acme.Tax;\n\npublic class Invoice {\n    public static final String CURRENCY = \"USD\";\n    public int calculate(int x) { return Tax.apply(x); }\n    public int calculate(int x, int y) { return x + y; }\n    public void close() {}\n    public int taxed(int x) { return Tax.apply(x); }\n}\n",
    )
    .unwrap();

    // Act
    let curr = extract_ok(
        &java_f,
        "Invoice.java",
        Some("Invoice.CURRENCY"),
        SliceKind::Value,
    );
    let close_sig = extract_ok(
        &java_f,
        "Invoice.java",
        Some("Invoice.close"),
        SliceKind::Signature,
    );
    let taxed_deps = extract_ok(
        &java_f,
        "Invoice.java",
        Some("Invoice.taxed"),
        SliceKind::Deps,
    );
    let amb = TreeSitterExtractor
        .extract(
            &java_f,
            "Invoice.java",
            Some("Invoice.calculate"),
            SliceKind::Signature,
        )
        .unwrap_err();

    // Assert
    assert!(curr.snapshot.as_deref().unwrap().contains("USD"));
    assert!(
        close_sig
            .snapshot
            .as_deref()
            .unwrap()
            .contains("public void close()")
    );
    assert_eq!(
        taxed_deps.canonical,
        "call:com.acme.Tax.apply\nimport:com.acme.Tax"
    );
    assert!(matches!(
        amb,
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        }
    ));
}

#[test]
fn test_treesitter_error_contracts_unsupported_missing_and_syntax_errors() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("Invoice.java");
    let broken_py = dir.path().join("broken.py");
    fs::write(&java_f, "public class Invoice { public void close() {} }\n").unwrap();
    fs::write(&broken_py, "def broken(:\n    pass\n").unwrap();
    let ext = TreeSitterExtractor;

    // Act
    let whole_sig = ext
        .extract(&java_f, "Invoice.java", None, SliceKind::Signature)
        .unwrap_err();
    let fn_val = ext
        .extract(
            &java_f,
            "Invoice.java",
            Some("Invoice.close"),
            SliceKind::Value,
        )
        .unwrap_err();
    let missing = ext
        .extract(
            &java_f,
            "Invoice.java",
            Some("Invoice.nope"),
            SliceKind::Exists,
        )
        .unwrap_err();
    let parse_err = ext
        .extract(&broken_py, "broken.py", None, SliceKind::Body)
        .unwrap_err();
    let broken_whole_sig = ext
        .extract(&broken_py, "broken.py", None, SliceKind::Signature)
        .unwrap_err();
    let broken_whole_val = ext
        .extract(&broken_py, "broken.py", None, SliceKind::Value)
        .unwrap_err();

    // Assert
    assert!(matches!(
        whole_sig,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
    assert!(matches!(
        broken_whole_sig,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
    assert!(matches!(
        broken_whole_val,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
    assert!(matches!(
        fn_val,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
    assert!(matches!(
        missing,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    assert!(matches!(
        parse_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_go_grouped_var_rust_attributes_wildcard_java_enum_and_ts_export_default() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let go_f = dir.path().join("vars.go");
    let rs_a = dir.path().join("mode_a.rs");
    let rs_b = dir.path().join("mode_b.rs");
    let java_f = dir.path().join("Status.java");
    let ts_a = dir.path().join("svc_a.ts");
    let ts_b = dir.path().join("svc_b.ts");

    fs::write(&go_f, "package p\nvar (\n    MaxRetries = 3\n)\n").unwrap();
    fs::write(
        &rs_a,
        "use std::io::prelude::*;\n#[derive(Debug)]\n#[serde(rename_all = \"lowercase\")]\npub enum Mode { Fast }\n",
    )
    .unwrap();
    fs::write(
        &rs_b,
        "use std::io::prelude::*;\n#[derive(Debug)]\n#[serde(rename_all = \"UPPERCASE\")]\npub enum Mode { Fast }\n",
    )
    .unwrap();
    fs::write(
        &java_f,
        "import staticdata.Helper;\npublic enum Status {\n    PENDING,\n    DONE;\n    public String code() { return Helper.format(); }\n}\n",
    )
    .unwrap();
    fs::write(
        &ts_a,
        "@Sealed(\"v1\")\nexport class Service {}\nexport default function boot(): void {}\n",
    )
    .unwrap();
    fs::write(
        &ts_b,
        "@Sealed(\"v2\")\nexport class Service {}\nexport default function boot(): void {}\n",
    )
    .unwrap();

    // Act
    let go_var = extract_ok(&go_f, "vars.go", Some("MaxRetries"), SliceKind::Value);
    let rs_sig_a = extract_ok(&rs_a, "mode_a.rs", Some("Mode"), SliceKind::Signature);
    let rs_sig_b = extract_ok(&rs_b, "mode_b.rs", Some("Mode"), SliceKind::Signature);
    let rs_deps = extract_ok(&rs_a, "mode_a.rs", None, SliceKind::Deps);
    let java_const = extract_ok(
        &java_f,
        "Status.java",
        Some("Status.PENDING"),
        SliceKind::Exists,
    );
    let java_method = extract_ok(&java_f, "Status.java", Some("Status.code"), SliceKind::Deps);
    let ts_cls_a = extract_ok(&ts_a, "svc_a.ts", Some("Service"), SliceKind::Signature);
    let ts_cls_b = extract_ok(&ts_b, "svc_b.ts", Some("Service"), SliceKind::Signature);
    let ts_boot = extract_ok(&ts_a, "svc_a.ts", Some("boot"), SliceKind::Signature);

    // Assert
    assert_eq!(go_var.snapshot.as_deref(), Some("3"));
    assert_ne!(rs_sig_a.sig, rs_sig_b.sig);
    assert!(
        rs_sig_a
            .snapshot
            .as_deref()
            .unwrap()
            .contains("#[serde(rename_all = \"lowercase\")]")
    );
    assert_eq!(rs_deps.canonical, "import:std::io::prelude::*");
    assert_eq!(java_const.canonical, "exists");
    assert_eq!(
        java_method.canonical,
        "call:staticdata.Helper.format\nimport:staticdata.Helper"
    );
    assert_ne!(ts_cls_a.sig, ts_cls_b.sig);
    assert!(
        ts_boot
            .snapshot
            .as_deref()
            .unwrap()
            .contains("function boot()")
    );
}

#[test]
fn test_symbol_syntax_error_and_broken_import_return_broken() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let sym_err_rs = dir.path().join("sym_err.rs");
    let bad_imp_py = dir.path().join("bad_imp.py");
    fs::write(&sym_err_rs, "pub fn broken_fn() { let x = ; }\n").unwrap();
    fs::write(
        &bad_imp_py,
        "import boto3 as\n\ndef process():\n    return boto3.client('sqs')\n",
    )
    .unwrap();
    let ext = TreeSitterExtractor;

    // Act
    let sym_res = ext.extract(
        &sym_err_rs,
        "sym_err.rs",
        Some("broken_fn"),
        SliceKind::Body,
    );
    let imp_res = ext.extract(&bad_imp_py, "bad_imp.py", Some("process"), SliceKind::Deps);

    // Assert
    assert!(matches!(
        sym_res,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
    assert!(matches!(
        imp_res,
        Err(ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        })
    ));
}

#[test]
fn test_js_class_fields_ts_method_decorators_export_const_and_tsx_jsx() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let js_f = dir.path().join("queue.js");
    let ts_a = dir.path().join("a.ts");
    let ts_b = dir.path().join("b.ts");
    let ts_c = dir.path().join("c.ts");
    let tsx_file = dir.path().join("Card.tsx");
    let jsx_file = dir.path().join("Badge.jsx");

    fs::write(
        &js_f,
        "export class Queue {\n  retries = 3;\n  run = (x) => { return x * 2; };\n}\n",
    )
    .unwrap();
    fs::write(
        &ts_a,
        "export const LIMIT = 10;\nexport class Svc {\n  @Guard('admin')\n  handle(): void {}\n}\n",
    )
    .unwrap();
    fs::write(
        &ts_b,
        "const LIMIT = 10;\nexport class Svc {\n  @Guard('viewer')\n  handle(): void {}\n}\n",
    )
    .unwrap();
    fs::write(&ts_c, "export let LIMIT = 10;\n").unwrap();
    fs::write(
        &tsx_file,
        "export function Card({ title }: { title: string }) { return <section>{title}</section>; }\n",
    )
    .unwrap();
    fs::write(
        &jsx_file,
        "export function Badge({ text }) { return <span>{text}</span>; }\n",
    )
    .unwrap();

    // Act
    let js_retries = extract_ok(&js_f, "queue.js", Some("Queue.retries"), SliceKind::Value);
    let js_run_sig = extract_ok(&js_f, "queue.js", Some("Queue.run"), SliceKind::Signature);
    let lim_val_a = extract_ok(&ts_a, "a.ts", Some("LIMIT"), SliceKind::Value);
    let lim_val_b = extract_ok(&ts_b, "b.ts", Some("LIMIT"), SliceKind::Value);
    let lim_sig_a = extract_ok(&ts_a, "a.ts", Some("LIMIT"), SliceKind::Signature);
    let lim_sig_b = extract_ok(&ts_b, "b.ts", Some("LIMIT"), SliceKind::Signature);
    let lim_sig_c = extract_ok(&ts_c, "c.ts", Some("LIMIT"), SliceKind::Signature);
    let m_a = extract_ok(&ts_a, "a.ts", Some("Svc.handle"), SliceKind::Signature);
    let m_b = extract_ok(&ts_b, "b.ts", Some("Svc.handle"), SliceKind::Signature);
    let tsx_sig = extract_ok(&tsx_file, "Card.tsx", Some("Card"), SliceKind::Signature);
    let jsx_sig = extract_ok(&jsx_file, "Badge.jsx", Some("Badge"), SliceKind::Signature);

    // Assert
    assert_eq!(js_retries.snapshot.as_deref(), Some("3"));
    assert!(!js_run_sig.snapshot.as_deref().unwrap().contains("return"));
    assert_eq!(lim_val_a.sig, lim_val_b.sig);
    assert_ne!(lim_sig_a.sig, lim_sig_b.sig);
    assert_ne!(lim_sig_a.sig, lim_sig_c.sig);
    assert_eq!(
        lim_sig_a.snapshot.as_deref(),
        Some("export const LIMIT = 10")
    );
    assert_ne!(m_a.sig, m_b.sig);
    assert!(m_a.snapshot.as_deref().unwrap().contains("@Guard('admin')"));
    assert!(
        tsx_sig
            .snapshot
            .as_deref()
            .unwrap()
            .contains("export function Card")
    );
    assert!(
        jsx_sig
            .snapshot
            .as_deref()
            .unwrap()
            .contains("export function Badge")
    );
}

#[test]
fn test_go_signature_errors_on_broken_top_level_import() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let broken_go = dir.path().join("broken.go");
    fs::write(
        &broken_go,
        "package p\nimport (\n    \"fmt\"\n    bad syntax here\n)\nfunc Keep() {}\n",
    )
    .unwrap();
    let src = fs::read_to_string(&broken_go).unwrap();
    let tree = parse_source(LanguageId::Go, &src).unwrap();

    // Act
    let err = extract_from_tree(
        LanguageId::Go,
        &src,
        &tree,
        Some("Keep"),
        SliceKind::Signature,
        "broken.go#Keep",
    )
    .unwrap_err();

    // Assert
    assert!(matches!(
        err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_go_const_continuation_rejects_syntax_error_in_inherited_type_across_all_slices() {
    // Arrange: Go const continuation `B` inherits broken type `[1+]int` from `A`
    let src = "package p\nconst (\n    A [1+]int = iota\n    B\n)\n";
    let tree = parse_source(LanguageId::Go, src).unwrap();

    // Act & Assert: every slice rejects `B` as Broken due to syntax error in inherited type
    for slice in [
        SliceKind::Body,
        SliceKind::Signature,
        SliceKind::Deps,
        SliceKind::Exists,
        SliceKind::Value,
    ] {
        let err = extract_from_tree(LanguageId::Go, src, &tree, Some("B"), slice, "const.go#B")
            .unwrap_err();
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ref detail,
                    ..
                } if detail.contains("syntax error inside target symbol")
            ),
            "expected Broken syntax error for Go const continuation on slice {slice}, got {err:?}"
        );
    }
}

#[test]
fn test_treesitter_ambiguous_symbol_error_caps_line_list_in_sorted_order() {
    // Arrange: 50 duplicate Python function definitions
    let mut src = String::with_capacity(50 * 16);
    for _ in 0..50 {
        src.push_str("def dup(): pass\n");
    }
    let tree = parse_source(LanguageId::Python, &src).unwrap();

    // Act
    let err = extract_from_tree(
        LanguageId::Python,
        &src,
        &tree,
        Some("dup"),
        SliceKind::Body,
        "dup.py#dup",
    )
    .unwrap_err();

    // Assert: error detail capped at first 10 sorted lines + "(and 40 more)"
    let ClaimLockError::TargetResolution {
        kind: IssueKind::AmbiguousTarget,
        detail,
        ..
    } = err
    else {
        panic!("expected AmbiguousTarget, got {err:?}");
    };
    assert_eq!(
        detail,
        "symbol 'dup' matched 50 definitions at lines 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, ... (and 40 more)"
    );
}

#[test]
fn test_parsed_source_memoizes_distinct_raw_java_overload_selectors() {
    use std::fmt::Write as _;

    // Arrange: Java method with substantial body queried via 500 distinct raw generic/whitespace variants
    let mut body = String::from(
        "import java.util.List;\npublic class Svc {\n    public int handle(List<String> items) {\n        int sum = 0;\n",
    );
    for i in 0..400usize {
        writeln!(body, "        sum += {i};").unwrap();
    }
    body.push_str("        return sum;\n    }\n}\n");
    let tree = parse_source(LanguageId::Java, &body).unwrap();
    let parsed = ParsedSource::new(LanguageId::Java, body, tree);
    let baseline = CompactEvidence::from(
        extract_from_tree_cached(
            &parsed,
            Some("Svc.handle(List)"),
            SliceKind::Body,
            "Svc.java#Svc.handle(List)",
        )
        .unwrap(),
    );

    // Act
    let start = std::time::Instant::now();
    for i in 0..500usize {
        let sel = format!("Svc.handle( List<T{i}> )");
        let ev = extract_compact_from_tree_cached(&parsed, Some(&sel), SliceKind::Body, "Svc.java")
            .unwrap();
        assert_eq!(ev, baseline);
    }
    let elapsed = start.elapsed();

    // Assert: all 500 raw variants coalesced onto a single AST memo entry
    let memo_len = parsed
        .extracted_memo
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .len();
    assert_eq!(memo_len, 1);
    assert!(
        elapsed < std::time::Duration::from_millis(400),
        "500 aliased Java raw selectors took too long: {elapsed:?}"
    );
}

#[test]
fn test_java_qualified_overload_selectors_disambiguate_same_simple_name_types() {
    // Arrange
    let src = concat!(
        "package com.app;\n",
        "import java.util.Date;\n",
        "import com.wild.*;\n",
        "public class Service {\n",
        "    public static class Inner {}\n",
        "    public String handle(Date d) { return \"util\"; }\n",
        "    public String handle(java.sql.Date d) { return \"sql\"; }\n",
        "    public String parse(LocalType x) { return \"pkg\"; }\n",
        "    public String parse(com.other.LocalType x) { return \"other\"; }\n",
        "    public String format(String s) { return \"lang\"; }\n",
        "    public String format(com.custom.String s) { return \"custom\"; }\n",
        "    public String wrap(Inner i) { return \"nested\"; }\n",
        "    public String wrap(com.ext.Inner i) { return \"ext\"; }\n",
        "    public String load(WildType... w) { return \"wild\"; }\n",
        "    public String load(com.alt.WildType... w) { return \"alt\"; }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act & Assert: every qualified pair resolves uniquely to the exact overload
    for (sel, expected_snippet) in [
        ("Service.handle(java.util.Date)", "\"util\""),
        ("Service.handle(java.sql.Date)", "\"sql\""),
        ("Service.parse(com.app.LocalType)", "\"pkg\""),
        ("Service.parse(com.other.LocalType)", "\"other\""),
        ("Service.format(java.lang.String)", "\"lang\""),
        ("Service.format(com.custom.String)", "\"custom\""),
        ("Service.wrap(Service.Inner)", "\"nested\""),
        ("Service.wrap(com.app.Service.Inner)", "\"nested\""),
        ("Service.wrap(com.ext.Inner)", "\"ext\""),
        ("Service.load(com.wild.WildType...)", "\"wild\""),
        ("Service.load(com.alt.WildType...)", "\"alt\""),
    ] {
        let ev = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Body, sel)
            .unwrap_or_else(|e| panic!("failed to resolve {sel}: {e:?}"));
        assert!(
            ev.snapshot.as_deref().unwrap().contains(expected_snippet),
            "selector {sel} resolved wrong overload: {:?}",
            ev.snapshot
        );
    }
}

#[test]
fn test_java_qualified_overload_selectors_reject_ambiguous_unknown_and_broken_imports() {
    // Arrange
    let src = "import java.util.Date;\npublic class Service {\n    public void handle(Date d) {}\n    public void handle(java.sql.Date d) {}\n}\n";
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );
    let broken_src =
        "import java.util.;\npublic class C { void f(Date d) {} void f(java.sql.Date d) {} }\n";
    let broken_parsed = ParsedSource::new(
        LanguageId::Java,
        broken_src.to_owned(),
        parse_source(LanguageId::Java, broken_src).unwrap(),
    );

    // Act
    let ambig = extract_from_tree_cached(
        &parsed,
        Some("Service.handle(Date)"),
        SliceKind::Body,
        "Service.java",
    )
    .unwrap_err();
    let missing = extract_from_tree_cached(
        &parsed,
        Some("Service.handle(com.nope.Date)"),
        SliceKind::Body,
        "Service.java",
    )
    .unwrap_err();
    let broken_err = extract_from_tree_cached(
        &broken_parsed,
        Some("C.f(java.sql.Date)"),
        SliceKind::Signature,
        "C.java",
    )
    .unwrap_err();

    // Assert
    assert!(matches!(
        ambig,
        ClaimLockError::TargetResolution {
            kind: IssueKind::AmbiguousTarget,
            ..
        }
    ));
    assert!(matches!(
        missing,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
    assert!(
        matches!(broken_err, ClaimLockError::TargetResolution { kind: IssueKind::Broken, ref detail, .. } if detail.contains("overload resolution"))
    );
}

#[test]
fn test_java_qualified_overloads_ignore_sibling_nested_types_and_static_import_collisions() {
    // Arrange
    let src = concat!(
        "import com.sec.*;\n",
        "import com.a.Foo;\n",
        "import static com.b.Bar.Foo;\n",
        "class App {\n",
        "    void handle(Config c) {}\n",
        "    void handle(com.alt.Config c) {}\n",
        "    void m(Foo f) {}\n",
        "    void m(com.other.Foo f) {}\n",
        "}\n",
        "class Unrelated {\n",
        "    static class Config {}\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act & Assert: `Unrelated.Config` does not shadow `com.sec.Config`, and `import static Bar.Foo`
    // does not clobber single-type `import com.a.Foo`.
    let cfg = extract_from_tree_cached(
        &parsed,
        Some("App.handle(com.sec.Config)"),
        SliceKind::Signature,
        "App.java",
    )
    .unwrap();
    let foo = extract_from_tree_cached(
        &parsed,
        Some("App.m(com.a.Foo)"),
        SliceKind::Signature,
        "App.java",
    )
    .unwrap();
    assert_eq!(cfg.snapshot.as_deref(), Some("void handle(Config c)"));
    assert_eq!(foo.snapshot.as_deref(), Some("void m(Foo f)"));
}

#[test]
fn test_java_qualified_overloads_enforce_jls_precedence_for_enclosing_and_static_imports() {
    // Arrange (M7): enclosing member types shadow single-type imports; qualified `Mid.Leaf`
    // resolves against enclosing `Outer.Mid`; mismatched single-static import does not fall back.
    let src = concat!(
        "package com.example;\n",
        "import other.pkg.Date;\n",
        "import static other.Types.Box;\n",
        "class Outer {\n",
        "    static class Date {}\n",
        "    static class Mid { static class Leaf {} }\n",
        "    String f(Date d) { return \"nested_date\"; }\n",
        "    String f(other.pkg.Date d) { return \"imported_date\"; }\n",
        "    String h(Mid.Leaf x) { return \"nested_leaf\"; }\n",
        "    String h(other.Leaf x) { return \"other_leaf\"; }\n",
        "    String g(Box b) { return \"static_box\"; }\n",
        "    String g(com.example.Box b) { return \"pkg_box\"; }\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act & Assert
    for (sel, expected) in [
        ("Outer.f(com.example.Outer.Date)", "\"nested_date\""),
        ("Outer.f(other.pkg.Date)", "\"imported_date\""),
        ("Outer.h(com.example.Outer.Mid.Leaf)", "\"nested_leaf\""),
        ("Outer.h(other.Leaf)", "\"other_leaf\""),
        ("Outer.g(other.Types.Box)", "\"static_box\""),
        ("Outer.g(com.example.Box)", "\"pkg_box\""),
    ] {
        let ev = extract_from_tree_cached(&parsed, Some(sel), SliceKind::Body, sel)
            .unwrap_or_else(|e| panic!("failed to resolve {sel}: {e:?}"));
        assert!(
            ev.snapshot.as_deref().unwrap().contains(expected),
            "{sel} resolved wrong overload: {:?}",
            ev.snapshot
        );
    }
}

#[test]
fn test_ts_auto_incremented_enum_members_drift_on_insertion_and_base_change() {
    // Arrange (L4b)
    let v1 = "export enum Role { Guest, Admin, Mod = 10, Owner }\n";
    let v2 = "export enum Role { Guest, Moderator, Admin, Mod = 10, Owner }\n";
    let v3 = "export enum Role { Guest, Admin, Mod = 20, Owner }\n";
    let parse_ts = |src: &str| {
        ParsedSource::new(
            LanguageId::TypeScript,
            src.to_owned(),
            parse_source(LanguageId::TypeScript, src).unwrap(),
        )
    };
    let (p1, p2, p3) = (parse_ts(v1), parse_ts(v2), parse_ts(v3));

    // Act & Assert: inserting `Moderator` drifts `Role.Admin` across body, signature, and value;
    // changing `Mod = 10` -> `20` drifts `Role.Owner` across body, signature, and value.
    for slice in [SliceKind::Body, SliceKind::Signature, SliceKind::Value] {
        let a1 = extract_from_tree_cached(&p1, Some("Role.Admin"), slice, "e.ts").unwrap();
        let a2 = extract_from_tree_cached(&p2, Some("Role.Admin"), slice, "e.ts").unwrap();
        assert_ne!(
            a1.sig, a2.sig,
            "Role.Admin ({slice:?}) must drift on insert"
        );

        let o1 = extract_from_tree_cached(&p1, Some("Role.Owner"), slice, "e.ts").unwrap();
        let o3 = extract_from_tree_cached(&p3, Some("Role.Owner"), slice, "e.ts").unwrap();
        assert_ne!(
            o1.sig, o3.sig,
            "Role.Owner ({slice:?}) must drift on base change"
        );
    }
}

#[test]
fn test_java_qualified_overload_matching_rejects_method_and_class_type_variables() {
    // Arrange (L5): method type variable `<Foo>` and class type variable `class Wrap<Foo>` shadow
    // `import com.a.Foo;` and must NOT match a qualified `com.a.Foo` overload selector.
    let src = concat!(
        "import com.a.Foo;\n",
        "class Box {\n",
        "    <Foo> void put(Foo x) {}\n",
        "    void put(com.b.Foo x) {}\n",
        "}\n",
        "class Wrap<Foo> {\n",
        "    void take(Foo x) {}\n",
        "}\n",
    );
    let parsed = ParsedSource::new(
        LanguageId::Java,
        src.to_owned(),
        parse_source(LanguageId::Java, src).unwrap(),
    );

    // Act
    let method_tv_err = extract_from_tree_cached(
        &parsed,
        Some("Box.put(com.a.Foo)"),
        SliceKind::Signature,
        "Box.java",
    )
    .unwrap_err();
    let class_tv_err = extract_from_tree_cached(
        &parsed,
        Some("Wrap.take(com.a.Foo)"),
        SliceKind::Signature,
        "Box.java",
    )
    .unwrap_err();
    let concrete = extract_from_tree_cached(
        &parsed,
        Some("Box.put(com.b.Foo)"),
        SliceKind::Signature,
        "Box.java",
    )
    .unwrap();
    let simple_tv = extract_from_tree_cached(
        &parsed,
        Some("Wrap.take(Foo)"),
        SliceKind::Signature,
        "Box.java",
    )
    .unwrap();

    // Assert
    for err in [method_tv_err, class_tv_err] {
        assert!(
            matches!(
                err,
                ClaimLockError::TargetResolution {
                    kind: IssueKind::Broken,
                    ref detail,
                    ..
                } if detail.contains("not found")
            ),
            "expected Broken not-found for type-variable qualified selector, got {err:?}"
        );
    }
    assert_eq!(concrete.snapshot.as_deref(), Some("void put(com.b.Foo x)"));
    assert_eq!(simple_tv.snapshot.as_deref(), Some("void take(Foo x)"));
}
