use std::fs;

use tempfile::TempDir;

use crate::extractors::treesitter::tests::extract_ok;
use crate::models::SliceKind;

#[test]
fn test_deps_filters_builtin_noise_calls_across_all_languages() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let go_f = dir.path().join("noise.go");
    let ts_f = dir.path().join("noise.ts");
    let rs_f = dir.path().join("noise.rs");
    let py_f = dir.path().join("noise.py");
    let java_f = dir.path().join("Noise.java");

    fs::write(
        &go_f,
        "package p\nimport \"example.com/svc\"\nfunc Run(xs []byte) {\n    _ = len(xs)\n    _ = append(xs, byte(1))\n    _ = string(xs)\n    svc.Send(xs)\n}\n",
    )
    .unwrap();
    fs::write(
        &ts_f,
        "import { send } from 'bus';\nexport function run(items: string[], obj: Record<string, number>) {\n  const keys = Object.keys(obj).map(k => k.trim()).filter(Boolean);\n  const n = Number(parseInt('42', 10));\n  send(keys, n);\n}\n",
    )
    .unwrap();
    fs::write(
        &rs_f,
        "use crate::db;\npub fn run(items: Vec<String>) -> Result<usize, String> {\n    let copy = items.clone().into_iter().map(|s| s.to_owned()).collect::<Vec<_>>();\n    db::persist(&copy);\n    Ok(copy.len())\n}\n",
    )
    .unwrap();
    fs::write(
        &py_f,
        "import httpx\ndef run(items: list[str]) -> int:\n    print(len(sorted(items)))\n    if isinstance(items, list):\n        httpx.post('https://example.test')\n    return int(len(items))\n",
    )
    .unwrap();
    fs::write(
        &java_f,
        "import com.acme.Client;\nimport java.util.List;\npublic class Noise {\n    void run(List<String> items) {\n        if (!items.isEmpty() && items.size() > 0) {\n            items.stream().filter(s -> s.equals(\"a\") && s.toString().length() > 0).map(Object::toString).collect(null);\n            Client.dispatch(items.iterator());\n        }\n    }\n}\n",
    )
    .unwrap();

    // Act
    let go_d = extract_ok(&go_f, "noise.go", Some("Run"), SliceKind::Deps);
    let ts_d = extract_ok(&ts_f, "noise.ts", Some("run"), SliceKind::Deps);
    let rs_d = extract_ok(&rs_f, "noise.rs", Some("run"), SliceKind::Deps);
    let py_d = extract_ok(&py_f, "noise.py", Some("run"), SliceKind::Deps);
    let java_d = extract_ok(&java_f, "Noise.java", Some("Noise.run"), SliceKind::Deps);

    // Assert
    assert_eq!(
        go_d.canonical,
        "call:example.com/svc.Send\nimport:example.com/svc"
    );
    assert_eq!(ts_d.canonical, "call:bus.send\nimport:bus.send");
    assert_eq!(rs_d.canonical, "call:crate::db::persist\nimport:crate::db");
    assert_eq!(py_d.canonical, "call:httpx.post\nimport:httpx");
    assert_eq!(
        java_d.canonical,
        "call:Object.toString\ncall:com.acme.Client.dispatch\nimport:com.acme.Client\nimport:java.util.List"
    );
}

#[test]
fn test_deps_preserves_domain_verbs_local_shadowed_builtins_and_filters_js_globals() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let java_f = dir.path().join("Client.java");
    let ts_f = dir.path().join("service.ts");
    let go_f = dir.path().join("shadow.go");
    fs::write(
        &java_f,
        concat!(
            "public class Client {\n",
            "    void sync(HttpClient http, Cache cache) {\n",
            "        var res = http.get(\"/v1\");\n",
            "        cache.put(\"k\", res);\n",
            "    }\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &ts_f,
        concat!(
            "export function sync(redis: any, repo: any, router: any, o: any) {\n",
            "  const n = Math.min(Object.keys(o).length, 10);\n",
            "  redis.keys('*');\n",
            "  repo.find(n);\n",
            "  router.replace('/done');\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        &go_f,
        "package p\nfunc max(a, b int) int { return a }\nfunc Compute(a, b int) int { return max(a, b) }\n",
    )
    .unwrap();

    // Act
    let j_deps = extract_ok(&java_f, "Client.java", Some("Client.sync"), SliceKind::Deps);
    let ts_deps = extract_ok(&ts_f, "service.ts", Some("sync"), SliceKind::Deps);
    let go_deps = extract_ok(&go_f, "shadow.go", Some("Compute"), SliceKind::Deps);

    // Assert
    assert_eq!(j_deps.canonical, "call:*.get\ncall:*.put");
    assert_eq!(
        ts_deps.canonical,
        "call:*.find\ncall:*.keys\ncall:*.replace"
    );
    assert_eq!(go_deps.canonical, "call:max");
}

#[test]
fn test_go_locally_shadowed_builtin_calls_bypass_noise_filter() {
    // Arrange (Pass 39 #36)
    let dir = TempDir::new().unwrap();
    let go_f = dir.path().join("shadow_builtins.go");
    fs::write(
        &go_f,
        concat!(
            "package p\n",
            "type T struct{}\n",
            "func ParamShadow(close func()) { close() }\n",
            "func ShortVarShadow(xs []int) int {\n",
            "    min := func(a, b int) int { return a }\n",
            "    len := func(s []int) int { return 0 }\n",
            "    return min(1, 2) + len(xs)\n",
            "}\n",
            "func VarDeclShadow() {\n",
            "    var close func()\n",
            "    close()\n",
            "}\n",
            "func (close T) RecvShadow() { close() }\n",
            "func UnshadowedBuiltins(ch chan int, xs []int) int {\n",
            "    close(ch)\n",
            "    return min(len(xs), 1)\n",
            "}\n",
        ),
    )
    .unwrap();

    // Act & Assert
    assert_eq!(
        extract_ok(
            &go_f,
            "shadow_builtins.go",
            Some("ParamShadow"),
            SliceKind::Deps
        )
        .canonical,
        "call:close"
    );
    assert_eq!(
        extract_ok(
            &go_f,
            "shadow_builtins.go",
            Some("ShortVarShadow"),
            SliceKind::Deps
        )
        .canonical,
        "call:len\ncall:min"
    );
    assert_eq!(
        extract_ok(
            &go_f,
            "shadow_builtins.go",
            Some("VarDeclShadow"),
            SliceKind::Deps
        )
        .canonical,
        "call:close"
    );
    assert_eq!(
        extract_ok(
            &go_f,
            "shadow_builtins.go",
            Some("T.RecvShadow"),
            SliceKind::Deps
        )
        .canonical,
        "call:close"
    );
    assert_eq!(
        extract_ok(
            &go_f,
            "shadow_builtins.go",
            Some("UnshadowedBuiltins"),
            SliceKind::Deps
        )
        .canonical,
        ""
    );
}
