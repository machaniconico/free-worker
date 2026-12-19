use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn json(path: impl AsRef<Path>) -> Value {
    serde_json::from_str(&fs::read_to_string(root().join(path)).unwrap()).unwrap()
}

#[test]
fn tauri_is_local_only() {
    let config = json("src-tauri/tauri.conf.json");
    let csp = config["app"]["security"]["csp"].as_str().unwrap();
    let mut directives = Vec::new();
    for rule in csp.split(';').filter(|r| !r.trim().is_empty()) {
        let mut parts = rule.split_whitespace();
        let directive = parts.next().unwrap();
        directives.push(directive);
        for source in parts {
            assert!(
                matches!(source, "'self'" | "'none'")
                    || matches!(
                        (directive, source),
                        ("connect-src", "ipc:" | "http://ipc.localhost")
                            | ("img-src", "data:" | "blob:")
                            | ("style-src", "'unsafe-inline'")
                    ),
                "unexpected CSP source: {directive} {source}"
            );
        }
    }
    assert!(directives.contains(&"default-src"));
    let mut count = 0;
    for entry in fs::read_dir(root().join("src-tauri/capabilities")).unwrap() {
        let path = entry.unwrap().path();
        if !path.extension().is_some_and(|ext| ext == "json") {
            continue;
        }
        count += 1;
        let cap = json(&path);
        assert!(
            cap["remote"].is_null(),
            "remote capability: {}",
            path.display()
        );
        for permission in cap["permissions"].as_array().unwrap() {
            assert!(
                matches!(
                    permission.as_str(),
                    Some("core:default" | "dialog:default" | "notification:default")
                ),
                "unreviewed permission in {}: {permission}",
                path.display()
            );
        }
    }
    assert!(count > 0, "no capability JSON files");
}

#[test]
fn node_migrations_are_frozen() {
    let mut files = fs::read_dir(root().join("packages/core/migrations"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    files.sort();
    assert_eq!(files.len(), 16);
    let frozen = json("fixtures/parity/migrations-frozen.json");
    for (i, path) in files.iter().enumerate() {
        let entry = &frozen["files"][i];
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with(&format!("{:04}_", i + 1)));
        assert_eq!(entry["name"], name);
        let sql = fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        assert_eq!(entry["sha256"], hex::encode(Sha256::digest(sql)), "{name}");
    }
}

// Skip only the annotated item, so production code below a test module is scanned too.
fn production(source: &str) -> String {
    let mut out = String::new();
    let mut skip_indent = None;
    for line in source.lines() {
        let code = line.trim();
        if code == "#[cfg(test)]" && skip_indent.is_none() {
            skip_indent = Some(line.len() - line.trim_start().len());
        } else if let Some(indent) = skip_indent {
            if line.len() - line.trim_start().len() == indent
                && (code == "}" || code.ends_with(';') || code.ends_with('}'))
            {
                skip_indent = None;
            }
        } else if !code.starts_with("//") {
            out.push_str(code);
            out.push('\n');
        }
    }
    out
}

fn floating_point(code: &str) -> bool {
    code.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|word| {
            matches!(
                word,
                "f32" | "f64" | "as_f32" | "as_f64" | "from_f32" | "from_f64"
            )
        })
        || code.contains("Value::Real")
}

fn dynamic_sql(source: &str) -> Option<&str> {
    source
        .match_indices("format")
        .chain(source.match_indices("push_str"))
        .find_map(|(pos, name)| {
            let call = source[pos + name.len()..].trim_start();
            let args = if name == "format" {
                call.strip_prefix('!')?
                    .trim_start()
                    .strip_prefix(['(', '[', '{'])?
            } else {
                call.strip_prefix('(')?
            }
            .trim_start();
            // Include quoted identifiers inside raw strings and escaped quotes inside ordinary strings.
            let template = if let Some(raw) = args.strip_prefix('r') {
                let (hashes, rest) = raw.split_once('"')?;
                rest.split_once(&format!("\"{hashes}"))?.0
            } else {
                let rest = args.strip_prefix('"')?;
                let end = rest
                    .match_indices('"')
                    .find(|(i, _)| !rest[..*i].ends_with('\\'))?
                    .0;
                &rest[..end]
            };
            if name == "format" && !template.contains('{') {
                return None;
            }
            let normalized = if args.starts_with('"') {
                template.replace(r"\n", "\n")
            } else {
                template.to_owned()
            };
            let mut sql = normalized.trim_start();
            while sql.starts_with("--") {
                sql = sql.split_once('\n')?.1.trim_start();
            }
            let upper = sql.to_ascii_uppercase();
            let mut words = upper.split_whitespace();
            let verb = words.next()?.trim_end_matches([';', '(']);
            const SQL: &[&str] = &[
                "SELECT",
                "INSERT",
                "REPLACE",
                "UPDATE",
                "DELETE",
                "WITH",
                "PRAGMA",
                "CREATE",
                "DROP",
                "ALTER",
                "WHERE",
                "LIMIT",
                "FROM",
                "JOIN",
                "AND",
                "OR",
                "VALUES",
                "SET",
                "ATTACH",
                "DETACH",
                "EXPLAIN",
                "BEGIN",
                "SAVEPOINT",
                "REINDEX",
                "ANALYZE",
            ];
            (SQL.contains(&verb)
                || (matches!(verb, "ORDER" | "GROUP") && words.next() == Some("BY")))
            .then_some(template)
        })
}

#[test]
fn scanner_covers_multiline_and_test_boundaries() {
    let source = production("#[cfg(test)]\nmod tests {\n    type Test = f32;\n}\nlet q = format!(\n r#\"select * FROM t WHERE id={id}\"#);");
    assert!(!floating_point(&source));
    for code in [
        "v.as_f64()",
        "v.as_f32()",
        "Number::from_f64(x)",
        "Number::from_f32(x)",
        "Value::Real(x)",
        "x as f32",
        "x: f64",
    ] {
        assert!(floating_point(code), "{code}");
    }
    assert!(!floating_point("my_f64_counter"));
    for code in [
        r#"format!("ATTACH DATABASE '{path}' AS other")"#,
        r#"format!("-- comment\n-- second\n SELECT * FROM {table}")"#,
        "format!(r\"-- comment\n UPDATE {table} SET x=1\")",
        r#"sql.push_str("SELECT * FROM ")"#,
        r#"sql.push_str(" WHERE id = ")"#,
    ] {
        assert!(dynamic_sql(code).is_some(), "{code}");
    }
    assert!(dynamic_sql(r#"msg.push_str("saved")"#).is_none());
    assert!(dynamic_sql(r#"format!("{from}-01")"#).is_none());
    assert!(dynamic_sql(&source).is_some());
    assert!(dynamic_sql(r##"format ! (r#"SELECT "id" FROM {table}"#)"##).is_some());
    assert!(dynamic_sql("format!(\"{year}-01-01\")").is_none());
}

fn scan(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            scan(&path);
            continue;
        }
        if !path.extension().is_some_and(|ext| ext == "rs") {
            continue;
        }
        let mut code = production(&fs::read_to_string(&path).unwrap());
        // The only floating point metric is customer churn, calculated from counts.
        if path.ends_with("services/subscription_metrics.rs") {
            code = code
                .replacen("pub churn_rate_percent: f64,", "", 1)
                .replacen(
                    "(ended_count as f64 * 100.0) / (month_start_active_count as f64)",
                    "",
                    1,
                );
        }
        for line in code.lines() {
            assert!(
                !floating_point(line),
                "floating point in {}: {line}",
                path.display()
            );
        }
        if let Some(sql) = dynamic_sql(&code) {
            panic!("dynamic SQL in {}: {sql}", path.display());
        }
    }
}

#[test]
fn integer_money_and_static_sql() {
    scan(&root().join("crates/core/src"));
    scan(&root().join("src-tauri/src"));
}
