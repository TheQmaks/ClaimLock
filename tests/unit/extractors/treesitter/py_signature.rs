use std::fs;

use tempfile::TempDir;

use crate::errors::ClaimLockError;
use crate::extractors::ExtractorRegistry;
use crate::models::{IssueKind, SliceKind};

#[test]
fn test_python_signature_strips_pep727_doc_prose_while_preserving_runtime_metadata() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let old_src = concat!(
        "from typing import Annotated\n",
        "from annotated_doc import Doc\n",
        "def get_redoc_html(\n",
        "    *,\n",
        "    redoc_js_url: Annotated[\n",
        "        str,\n",
        "        Doc(\"\"\"\n",
        "        The URL to use to load ReDoc.\n",
        "        \"\"\"),\n",
        "    ] = \"https://cdn.example/redoc.js\",\n",
        "    limit: Annotated[int, Query(gt=0), Doc(\"Old prose\")] = 10,\n",
        ") -> str:\n",
        "    return redoc_js_url\n",
    );
    let new_src = concat!(
        "from typing import Annotated\n",
        "from annotated_doc import Doc\n",
        "def get_redoc_html(\n",
        "    *,\n",
        "    redoc_js_url: Annotated[\n",
        "        str,\n",
        "        Doc(\"\"\"\n",
        "        The URL to use to load ReDoc.\n",
        "        Read more at https://fastapi.tiangolo.com/how-to/custom-docs-ui-assets/\n",
        "        \"\"\"),\n",
        "    ] = \"https://cdn.example/redoc.js\",\n",
        "    limit: Annotated[int, Query(gt=0), Doc(\"Updated link prose\")] = 10,\n",
        ") -> str:\n",
        "    return redoc_js_url\n",
    );
    let changed_meta_src = old_src.replace("Query(gt=0)", "Query(gt=1)");
    fs::write(dir.path().join("old.py"), old_src).unwrap();
    fs::write(dir.path().join("new.py"), new_src).unwrap();
    fs::write(dir.path().join("meta.py"), changed_meta_src).unwrap();

    // Act
    let mut reg = ExtractorRegistry::new();
    let old_ev = reg
        .extract(
            dir.path(),
            "old.py",
            Some("get_redoc_html"),
            SliceKind::Signature,
        )
        .unwrap();
    let new_ev = reg
        .extract(
            dir.path(),
            "new.py",
            Some("get_redoc_html"),
            SliceKind::Signature,
        )
        .unwrap();
    let meta_ev = reg
        .extract(
            dir.path(),
            "meta.py",
            Some("get_redoc_html"),
            SliceKind::Signature,
        )
        .unwrap();

    // Assert: editing Doc(...) prose keeps canonical sig identical; runtime Query(gt=...) still fires
    assert_eq!(old_ev.sig, new_ev.sig);
    assert_ne!(old_ev.sig, meta_ev.sig);
    let snap = new_ev.snapshot.unwrap();
    assert!(!snap.contains("Read more"), "Doc prose leaked: {snap}");
    assert!(snap.contains("redoc_js_url: str = \"https://cdn.example/redoc.js\""));
    assert!(snap.contains("Query(gt=0)"));
}

#[test]
fn test_python_signature_normalizes_pep604_optional_and_union_types_only_in_annotations() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let old_src = concat!(
        "from typing import Annotated, Any, Optional, Union\n",
        "from annotated_doc import Doc\n",
        "def get_openapi(\n",
        "    title: str,\n",
        "    summary: Optional[str] = None,\n",
        "    routes: Union[list[str], None] = None,\n",
        "    contact: Optional[dict[str, Union[str, Any]]] = None,\n",
        "    docs_url: Annotated[Optional[str], Doc(\"old\")] = \"/docs\",\n",
        "    flags: int = 1 | 2,\n",
        ") -> Optional[dict[str, Any]]:\n",
        "    return None\n",
    );
    let new_src = concat!(
        "from typing import Annotated, Any\n",
        "from annotated_doc import Doc\n",
        "def get_openapi(\n",
        "    title: str,\n",
        "    summary: str | None = None,\n",
        "    routes: list[str] | None = None,\n",
        "    contact: dict[str, Any | str] | None = None,\n",
        "    docs_url: str | None = \"/docs\",\n",
        "    flags: int = 1 | 2,\n",
        ") -> dict[str, Any] | None:\n",
        "    return None\n",
    );
    let changed_default = new_src.replace("1 | 2", "2 | 1");
    fs::write(dir.path().join("old.py"), old_src).unwrap();
    fs::write(dir.path().join("new.py"), new_src).unwrap();
    fs::write(dir.path().join("def.py"), changed_default).unwrap();

    // Act
    let mut reg = ExtractorRegistry::new();
    let old_ev = reg
        .extract(
            dir.path(),
            "old.py",
            Some("get_openapi"),
            SliceKind::Signature,
        )
        .unwrap();
    let new_ev = reg
        .extract(
            dir.path(),
            "new.py",
            Some("get_openapi"),
            SliceKind::Signature,
        )
        .unwrap();
    let def_ev = reg
        .extract(
            dir.path(),
            "def.py",
            Some("get_openapi"),
            SliceKind::Signature,
        )
        .unwrap();

    // Assert: PEP 604 + Doc unwrapping match identically, while bitwise `|` in default stays order-sensitive
    assert_eq!(old_ev.sig, new_ev.sig);
    assert_ne!(new_ev.sig, def_ev.sig);
}

#[test]
fn test_python_annotated_runtime_metadata_pipe_remains_order_sensitive() {
    // Non-commutative `|` inside Annotated runtime metadata must remain order-sensitive (with or without Doc)
    let dir = TempDir::new().unwrap();
    let meta_a = concat!(
        "from typing import Annotated\n",
        "from annotated_doc import Doc\n",
        "def endpoint(cfg: Annotated[dict, Field(default=BASE | OVERRIDE)]) -> None:\n",
        "    pass\n",
        "def endpoint_doc(cfg: Annotated[dict, Doc(\"d\"), Field(default=BASE | OVERRIDE)]) -> None:\n",
        "    pass\n",
    );
    let meta_b = meta_a.replace("BASE | OVERRIDE", "OVERRIDE | BASE");
    fs::write(dir.path().join("meta_a.py"), meta_a).unwrap();
    fs::write(dir.path().join("meta_b.py"), meta_b).unwrap();
    let mut reg = ExtractorRegistry::new();
    let ma1 = reg
        .extract(
            dir.path(),
            "meta_a.py",
            Some("endpoint"),
            SliceKind::Signature,
        )
        .unwrap();
    let mb1 = reg
        .extract(
            dir.path(),
            "meta_b.py",
            Some("endpoint"),
            SliceKind::Signature,
        )
        .unwrap();
    let ma2 = reg
        .extract(
            dir.path(),
            "meta_a.py",
            Some("endpoint_doc"),
            SliceKind::Signature,
        )
        .unwrap();
    let mb2 = reg
        .extract(
            dir.path(),
            "meta_b.py",
            Some("endpoint_doc"),
            SliceKind::Signature,
        )
        .unwrap();
    assert_ne!(ma1.sig, mb1.sig);
    assert_ne!(ma2.sig, mb2.sig);
}

#[test]
fn test_python_function_and_method_parameter_selectors_value_signature_and_exists() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let src = concat!(
        "from typing import Annotated, Optional\n",
        "from annotated_doc import Doc\n",
        "class FastAPI:\n",
        "    def __init__(\n",
        "        self,\n",
        "        *,\n",
        "        debug: bool = False,\n",
        "        docs_url: Annotated[Optional[str], Doc(\"Swagger UI URL\")] = \"/docs\",\n",
        "        required_arg: str,\n",
        "        **extra: object,\n",
        "    ) -> None:\n",
        "        pass\n",
        "def helper(timeout: int = 30) -> int:\n",
        "    return timeout\n",
    );
    fs::write(dir.path().join("app.py"), src).unwrap();

    // Act
    let mut reg = ExtractorRegistry::new();
    let ex = |r: &mut ExtractorRegistry, sel: &str, sl: SliceKind| {
        r.extract(dir.path(), "app.py", Some(sel), sl)
    };
    let docs_val = ex(&mut reg, "FastAPI.__init__.docs_url", SliceKind::Value).unwrap();
    let docs_sig = ex(&mut reg, "FastAPI.__init__.docs_url", SliceKind::Signature).unwrap();
    let helper_val = ex(&mut reg, "helper.timeout", SliceKind::Value).unwrap();
    let extra_exists = ex(&mut reg, "FastAPI.__init__.extra", SliceKind::Exists).unwrap();
    let no_default_err =
        ex(&mut reg, "FastAPI.__init__.required_arg", SliceKind::Value).unwrap_err();
    let missing_err = ex(&mut reg, "FastAPI.__init__.nonexistent", SliceKind::Exists).unwrap_err();

    // Assert
    assert_eq!(docs_val.snapshot.as_deref(), Some("\"/docs\""));
    assert_eq!(helper_val.snapshot.as_deref(), Some("30"));
    assert_eq!(extra_exists.canonical, "exists");
    let sig_snap = docs_sig.snapshot.unwrap();
    assert!(!sig_snap.contains("Swagger UI URL"));
    assert!(sig_snap.contains("\"/docs\""));
    assert!(matches!(
        no_default_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::UnsupportedSlice,
            ..
        }
    ));
    assert!(matches!(
        missing_err,
        ClaimLockError::TargetResolution {
            kind: IssueKind::Broken,
            ..
        }
    ));
}

#[test]
fn test_python_class_signature_excludes_private_methods_and_keeps_dunders() {
    // Arrange: two versions of `Agent` differing ONLY in private `_helper` / `__mangled` methods
    let dir = TempDir::new().unwrap();
    let v1 = concat!(
        "class Agent:\n",
        "    retries: int = 1\n",
        "    def __init__(self, model: str) -> None:\n",
        "        self.model = model\n",
        "    def __post_init__(self) -> None:\n",
        "        pass\n",
        "    def run(self, prompt: str) -> str:\n",
        "        return self._format(prompt)\n",
        "    @staticmethod\n",
        "    def _format(text: str) -> str:\n",
        "        return text.strip()\n",
        "    def __mangled(self) -> int:\n",
        "        return 1\n",
    );
    let v2 = concat!(
        "class Agent:\n",
        "    retries: int = 1\n",
        "    def __init__(self, model: str) -> None:\n",
        "        self.model = model\n",
        "    def __post_init__(self) -> None:\n",
        "        pass\n",
        "    def run(self, prompt: str) -> str:\n",
        "        return self._format_v2(prompt)\n",
        "    @staticmethod\n",
        "    def _format_v2(text: str, extra: bool = False) -> str:\n",
        "        return text\n",
        "    def _new_helper(self) -> None:\n",
        "        pass\n",
    );
    let v3_dunder_changed = concat!(
        "class Agent:\n",
        "    retries: int = 1\n",
        "    def __init__(self, model: str, retries: int = 2) -> None:\n",
        "        self.model = model\n",
        "    def __post_init__(self) -> None:\n",
        "        pass\n",
        "    def run(self, prompt: str) -> str:\n",
        "        return prompt\n",
    );
    fs::write(dir.path().join("a.py"), v1).unwrap();
    fs::write(dir.path().join("b.py"), v2).unwrap();
    fs::write(dir.path().join("c.py"), v3_dunder_changed).unwrap();

    // Act
    let mut reg = ExtractorRegistry::new();
    let s1 = reg
        .extract(dir.path(), "a.py", Some("Agent"), SliceKind::Signature)
        .unwrap();
    let s2 = reg
        .extract(dir.path(), "b.py", Some("Agent"), SliceKind::Signature)
        .unwrap();
    let s3 = reg
        .extract(dir.path(), "c.py", Some("Agent"), SliceKind::Signature)
        .unwrap();
    let direct_priv = reg
        .extract(
            dir.path(),
            "a.py",
            Some("Agent._format"),
            SliceKind::Signature,
        )
        .unwrap();

    // Assert: private method churn is ignored, dunder/public signature changes are caught,
    // and directly targeting `#Agent._format (signature)` still works.
    assert_eq!(s1.sig, s2.sig);
    assert_ne!(s1.sig, s3.sig);
    let snap = s1.snapshot.as_deref().unwrap();
    assert!(snap.contains("def __init__"));
    assert!(snap.contains("def __post_init__"));
    assert!(snap.contains("def run"));
    assert!(!snap.contains("_format"));
    assert!(!snap.contains("__mangled"));
    assert!(
        direct_priv
            .snapshot
            .as_deref()
            .unwrap()
            .contains("def _format")
    );
}
