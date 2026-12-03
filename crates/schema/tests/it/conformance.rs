use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use pixy_schema::{CompileOptions, Draft, Value, compile, formats::formats};
use serde::Deserialize;

#[derive(Deserialize)]
struct Group {
    description: String,
    schema: serde_json::Value,
    tests: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    description: String,
    data: serde_json::Value,
    valid: bool,
}

const KNOWN_FAILURES: &[&str] = &[
    "draft2020-12/vocabulary > schema that uses custom metaschema with with no validation vocabulary > no validation: invalid number, but it still validates",
    "draft2020-12/optional/format-assertion > schema that uses custom metaschema with format-assertion: false > format-assertion: false: invalid string",
    "draft2020-12/optional/format-assertion > schema that uses custom metaschema with format-assertion: true > format-assertion: true: invalid string",
    "draft2020-12/optional/cross-draft > refs to historic drafts are processed as historic drafts > first item not a string is valid",
    "draft7/optional/cross-draft > refs to future drafts are processed as future drafts > missing bar is invalid",
    "draft7/optional/content > validation of string-encoded content based on media type > an invalid JSON document",
    "draft7/optional/content > validation of binary string-encoding > an invalid base64 string (% is not a valid character)",
    "draft7/optional/content > validation of binary-encoded media type documents > a validly-encoded invalid JSON document",
    "draft7/optional/content > validation of binary-encoded media type documents > an invalid base64 string that is valid JSON",
];

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/schema/test/fixtures")
}

fn json_paths(root: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<_> = fs::read_dir(root)
        .expect("read fixture directory")
        .map(|entry| entry.expect("read fixture entry").path())
        .collect();
    paths.sort();
    paths
        .into_iter()
        .flat_map(|path| {
            if path.is_dir() {
                json_paths(&path)
            } else if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                vec![path]
            } else {
                Vec::new()
            }
        })
        .collect()
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> T {
    let source = fs::read_to_string(path).expect("read fixture");
    serde_json::from_str(&source).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn path_name(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .expect("fixture root prefix")
        .components()
        .map(|part| part.as_os_str().to_str().expect("UTF-8 fixture path"))
        .collect::<Vec<_>>()
        .join("/")
}

fn suite_schemas() -> HashMap<String, Value> {
    let fixtures = fixtures();
    let remotes = fixtures.join("json-schema-test-suite/remotes");
    let mut schemas: HashMap<_, _> = json_paths(&remotes)
        .into_iter()
        .map(|path| {
            let name = path_name(&path, &remotes);
            (
                format!("http://localhost:1234/{name}"),
                Value::from(read_json::<serde_json::Value>(&path)),
            )
        })
        .collect();
    let meta = fixtures.join("meta-schemas");
    let mut add = |uri: &str, name: &str| {
        schemas.insert(
            uri.to_owned(),
            Value::from(read_json::<serde_json::Value>(&meta.join(name))),
        );
    };
    add(
        "http://json-schema.org/draft-07/schema",
        "draft-07-schema.json",
    );
    add(
        "https://json-schema.org/draft/2020-12/schema",
        "draft2020-12-schema.json",
    );
    for vocabulary in [
        "core",
        "applicator",
        "unevaluated",
        "validation",
        "meta-data",
        "format-annotation",
        "content",
    ] {
        add(
            &format!("https://json-schema.org/draft/2020-12/meta/{vocabulary}"),
            &format!("draft2020-12-meta-{vocabulary}.json"),
        );
    }
    schemas
}

#[test]
fn original_check_and_errors() {
    let root = fixtures().join("json-schema-test-suite/tests");
    let schemas = suite_schemas();
    let mut failures = Vec::new();
    let mut seen = 0;
    let mut known = 0;
    for (dir, draft) in [
        ("draft2020-12", Draft::Draft2020),
        ("draft7", Draft::Draft7),
    ] {
        for path in json_paths(&root.join(dir)) {
            let name = path_name(&path.with_extension(""), &root);
            let formats = if name.contains("/optional/format/") {
                formats()
            } else {
                HashMap::new()
            };
            let options = CompileOptions {
                draft,
                formats,
                schemas: schemas.clone(),
                ..Default::default()
            };
            for Group {
                description,
                schema,
                tests,
            } in read_json::<Vec<Group>>(&path)
            {
                let validator = match compile(schema, options.clone()) {
                    Ok(validator) => validator,
                    Err(error) => {
                        failures.push(format!("{name} > {description}: {error}"));
                        continue;
                    }
                };
                for case in tests {
                    seen += 1;
                    let case_name = format!("{name} > {description} > {}", case.description);
                    let known_failure = KNOWN_FAILURES.contains(&case_name.as_str());
                    known += usize::from(known_failure);
                    let value = Value::from(case.data);
                    let actual = validator.check(&value);
                    if (actual == case.valid) == known_failure {
                        failures.push(format!("{case_name}: check={actual}, fixture={}, known failure={known_failure}", case.valid));
                    }
                    if validator.errors(&value).is_empty() != actual {
                        failures.push(format!("{case_name}: errors disagree with check"));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(seen, 4213);
    assert_eq!(known, KNOWN_FAILURES.len());
}

#[test]
fn ignores_dynamic_anchors_in_unentered_resources() {
    let schema = serde_json::json!({
        "$id": "https://example.com/root",
        "$defs": {
            "dormant": {"$id": "unreachable", "$dynamicAnchor": "name", "not": 1}
        },
        "$ref": "https://example.com/base"
    });
    let base = Value::from(serde_json::json!({
        "$id": "https://example.com/base",
        "$defs": {"value": {"$dynamicAnchor": "name", "type": "string"}},
        "$dynamicRef": "#name"
    }));
    let validator = compile(
        schema,
        CompileOptions {
            schemas: HashMap::from([("https://example.com/base".into(), base)]),
            ..Default::default()
        },
    )
    .expect("compile");
    assert!(validator.check(&Value::from("value")));
    assert!(!validator.check(&Value::Number(1.0)));
}

#[test]
fn malformed_dynamic_target_errors_only_when_selected() {
    let schema = serde_json::json!({
        "$id": "https://example.com/root",
        "$defs": {"invalid": {"$dynamicAnchor": "name", "not": 1}},
        "anyOf": [{"type": "string"}, {"$ref": "https://example.com/base"}]
    });
    let base = Value::from(serde_json::json!({
        "$id": "https://example.com/base",
        "$defs": {"value": {"$dynamicAnchor": "name", "type": "number"}},
        "$dynamicRef": "#name"
    }));
    let validator = compile(
        schema,
        CompileOptions {
            schemas: HashMap::from([("https://example.com/base".into(), base)]),
            ..Default::default()
        },
    )
    .expect("compile succeeds before target selection");
    assert!(validator.check(&Value::from("value")));
    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        validator.check(&Value::Number(1.0))
    }))
    .expect_err("invalid dynamic target");
    assert_eq!(
        failure.downcast_ref::<String>().map(String::as_str),
        Some("A schema must be an object or a boolean, got 1")
    );
}
