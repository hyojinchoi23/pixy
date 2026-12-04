use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use pixy_codemode::runtime::execution::{VmChannel, VmEvents, VmLauncher};
use pixy_codemode::runtime::prelude_source::PRELUDE_SOURCE;
use pixy_codemode::runtime::protocol::VmStartData;
use pixy_codemode::{
    AbortController, CodemodeExecuteOptions, CodemodeOutputItem, CodemodeSandboxBase,
    CodemodeSandboxBaseOptions, CodemodeTool, MAX_OUTPUT_CHARS, MAX_OUTPUT_ITEMS,
};
use serde_json::{Value, json};

use crate::common::{
    Backend, create, create_with_tools, echo, error_of, run, texts, try_create, value_of,
    wait_until,
};

const PNG: &str = "iVBORw0KGgo=";
const JPEG: &str = "/9j/4A==";
const GIF: &str = "R0lGODlh";
const WEBP: &str = "UklGRgAAAABXRUJQ";

fn with_images(code: &str) -> String {
    code.replace("@PNG@", PNG)
        .replace("@JPEG@", JPEG)
        .replace("@GIF@", GIF)
        .replace("@WEBP@", WEBP)
}

#[tokio::test]
async fn embedded_sources_parse_as_javascript() {
    assert!(PRELUDE_SOURCE.contains("262144"));
    assert!(PRELUDE_SOURCE.contains("1048576"));
    assert!(PRELUDE_SOURCE.contains("16777216"));
    assert!(PRELUDE_SOURCE.contains("100000"));
    let sandbox = create_with_tools(Backend::Worker, vec![]);
    assert_eq!(value_of(&run(&sandbox, "return 1").await), json!(1));
}

#[tokio::test]
async fn returns_the_scripts_return_value_after_a_json_round_trip() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(&sandbox, "return { a: 1, b: [true, 'x'] }").await;
        assert_eq!(
            value_of(&result),
            json!({ "a": 1, "b": [true, "x"] }),
            "{backend:?}"
        );
        assert!(
            result.output().is_empty() && result.calls().is_empty(),
            "{backend:?}"
        );
        assert_eq!(
            value_of(&run(&sandbox, "return 'plain'").await),
            json!("plain")
        );
        let empty = run(&sandbox, "").await;
        assert!(empty.is_ok() && empty.value().is_none(), "{backend:?}");
    }
}

#[tokio::test]
async fn supports_top_level_await() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(
            &sandbox,
            "const x = await Promise.resolve(41); return x + 1",
        )
        .await;
        assert_eq!(value_of(&result), json!(42), "{backend:?}");
    }
}

#[tokio::test]
async fn allows_a_local_tools_or_console_declaration() {
    for backend in Backend::ALL {
        for (declaration, name) in [
            ("const", "tools"),
            ("let", "tools"),
            ("const", "console"),
            ("let", "console"),
        ] {
            let sandbox = create_with_tools(backend, vec![echo()]);
            let code = "
                DECL NAME = await globalThis.tools.echo(\"local\");
                text(NAME);
                globalThis.console.log(\"global\");
                return await globalThis.tools.echo(\"global\");
            "
            .replace("DECL", declaration)
            .replace("NAME", name);
            let result = run(&sandbox, &code).await;
            assert_eq!(
                value_of(&result),
                json!("global"),
                "{backend:?} {declaration} {name}"
            );
            assert_eq!(
                result.output(),
                [
                    CodemodeOutputItem::text("local"),
                    CodemodeOutputItem::console("global")
                ],
                "{backend:?} {declaration} {name}"
            );
            let calls: Vec<_> = result
                .calls()
                .iter()
                .map(|call| (call.name.as_str(), call.status))
                .collect();
            assert_eq!(
                calls,
                [
                    ("echo", pixy_codemode::CodemodeCallStatus::Ok),
                    ("echo", pixy_codemode::CodemodeCallStatus::Ok)
                ]
            );
        }
    }
}

#[tokio::test]
async fn collects_text_image_and_console_output_in_order() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let code = with_images(
            r#"
            console.log("hello", 1, { a: 1 });
            text({ json: true });
            text(undefined);
            text(7);
            image("data:image/png;base64,@PNG@");
            image({ image_url: "data:image/jpeg;base64,@JPEG@" });
            image({ type: "image", data: "@GIF@", mimeType: "image/gif" });
            image("data:image/png;base64,@WEBP@");
            image({ type: "image", data: "@PNG@" });
            console.error(new Error("bad"));
            return null;
        "#,
        );
        let result = run(&sandbox, &code).await;
        assert!(result.is_ok(), "{backend:?}: {result:?}");
        let output = result.output();
        assert_eq!(
            &output[..output.len() - 1],
            [
                CodemodeOutputItem::console("hello 1 {\"a\":1}"),
                CodemodeOutputItem::text("{\"json\":true}"),
                CodemodeOutputItem::text("undefined"),
                CodemodeOutputItem::text("7"),
                CodemodeOutputItem::image(PNG, "image/png"),
                CodemodeOutputItem::image(JPEG, "image/jpeg"),
                CodemodeOutputItem::image(GIF, "image/gif"),
                CodemodeOutputItem::image(WEBP, "image/webp"),
                CodemodeOutputItem::image(PNG, "image/png"),
            ],
            "{backend:?}"
        );
        match output.last() {
            Some(CodemodeOutputItem::Text {
                text,
                console: true,
            }) => {
                assert!(text.starts_with("Error: bad"), "{text}");
            }
            other => panic!("unexpected last item {other:?}"),
        }
    }
}

#[tokio::test]
async fn prints_non_finite_numbers_in_console_output_and_thrown_values_like_text() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let logged = run(
            &sandbox,
            "console.log(\"avg\", 0 / 0, 1 / 0, -1 / 0, { a: 1 }); text(0 / 0);",
        )
        .await;
        assert_eq!(
            logged.output(),
            [
                CodemodeOutputItem::console("avg NaN Infinity -Infinity {\"a\":1}"),
                CodemodeOutputItem::text("NaN"),
            ],
            "{backend:?}"
        );
        let thrown = run(&sandbox, "throw NaN").await;
        let error = error_of(&thrown);
        assert_eq!(error.kind, pixy_codemode::CodemodeErrorKind::Script);
        assert_eq!(error.message, "NaN");
    }
}

#[tokio::test]
async fn rejects_invalid_text_and_image_arguments() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(
            &sandbox,
            r#"
            const errors = [];
            const circular = {};
            circular.self = circular;
            for (const run of [
                () => text(circular),
                () => image(""),
                () => image("https://example.com/a.png"),
                () => image("data:image/png,raw"),
                () => image({ type: "text", text: "x" }),
                () => image({ type: "image", data: "" }),
                () => image(42),
                () => image("data:image/png;base64,AAAA!"),
                () => image("data:image/png;base64,AAAAA"),
                () => image("data:image/png;base64,AA=A"),
                () => image("data:image/png;base64,"),
                () => image("data:image/png;base64,AAAA\n[Output truncated]"),
                () => image({ type: "image", data: "AAAA!", mimeType: "image/png" }),
                () => image("data:image/png;base64,AAAA"),
                () => image("data:image/png;base64,QUJD"),
                () => image("data:image/jpeg;base64,/9j/9w=="),
            ]) {
                try { run(); errors.push("no error"); } catch (error) { errors.push(error.name + ": " + error.message); }
            }
            return errors;
        "#,
        )
        .await;
        assert!(result.is_ok(), "{backend:?}: {result:?}");
        assert!(result.output().is_empty());
        let errors: Vec<String> = serde_json::from_value(value_of(&result)).expect("strings");
        assert!(
            errors[0].starts_with("TypeError: ") && errors[0].contains("circular"),
            "{}",
            errors[0]
        );
        let expected_image = "TypeError: image expects a non-empty image URL string, an object with image_url, or an image block { type: \"image\", data, mimeType }";
        let invalid_base64 = "TypeError: invalid image output. The image data is not valid base64 (truncated or corrupted?)";
        let not_an_image = "TypeError: invalid image output. The image data is not a PNG, JPEG, GIF, or WebP image";
        let mut expected = vec![
            expected_image.to_owned(),
            "TypeError: remote image URLs are not supported in tool outputs. Pass a base64 data URI instead".to_owned(),
            "TypeError: invalid image output. Pass a base64 data URI instead".to_owned(),
            "TypeError: image only accepts image blocks, got \"text\"".to_owned(),
            "TypeError: image expected image block data".to_owned(),
            expected_image.to_owned(),
        ];
        expected.extend(std::iter::repeat_n(invalid_base64.to_owned(), 6));
        expected.extend(std::iter::repeat_n(not_an_image.to_owned(), 3));
        assert_eq!(&errors[1..], expected.as_slice(), "{backend:?}");
    }
}

#[tokio::test]
async fn accepts_wrapped_and_large_base64_image_data() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let large = format!("iVBORw0KGgoA{}", "QUJD".repeat(256 * 1024));
        let code = format!(
            "image(\"data:image/png;base64,iVBORw0K\\r\\nGgo=\\n\");\nimage(\"data:image/png;base64,{large}\");"
        );
        let result = run(&sandbox, &code).await;
        assert!(result.is_ok(), "{backend:?}: {:?}", result.error());
        assert_eq!(
            result.output(),
            [
                CodemodeOutputItem::image(PNG, "image/png"),
                CodemodeOutputItem::image(large.clone(), "image/png"),
            ],
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn ends_the_script_successfully_on_exit_keeping_output_and_store_writes() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![echo()]);
        let result = run(
            &sandbox,
            r#"
            text("before");
            store("k", 1);
            await tools.echo(1);
            try { exit(); } catch {}
            text("after");
            return "unreachable";
        "#,
        )
        .await;
        assert!(
            result.is_ok() && result.value().is_none(),
            "{backend:?}: {result:?}"
        );
        assert_eq!(result.output(), [CodemodeOutputItem::text("before")]);
        let writes = result.store_writes().expect("writes");
        assert_eq!(writes.set.get("k"), Some(&json!(1)));
        assert!(writes.delete.is_empty());
    }
}

#[tokio::test]
async fn keeps_output_produced_before_a_failure() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(&sandbox, "text(\"partial\");\nthrow new Error(\"boom\")").await;
        assert!(!result.is_ok(), "{backend:?}");
        assert_eq!(result.output(), [CodemodeOutputItem::text("partial")]);
    }
}

#[tokio::test]
async fn reports_syntax_errors_with_the_scripts_line_number() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(&sandbox, "const a = 1;\nconst b = ;\nreturn a").await;
        let error = error_of(&result);
        assert_eq!(error.kind, pixy_codemode::CodemodeErrorKind::Script);
        assert_eq!(error.name.as_deref(), Some("SyntaxError"));
        assert!(
            error
                .stack
                .as_deref()
                .unwrap_or("")
                .contains("codemode.js:2"),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn reports_thrown_errors_with_the_scripts_line_number() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(&sandbox, "const a = 1;\nthrow new TypeError('boom ' + a)").await;
        let error = error_of(&result);
        assert_eq!(error.kind, pixy_codemode::CodemodeErrorKind::Script);
        assert_eq!(error.name.as_deref(), Some("TypeError"));
        assert_eq!(error.message, "boom 1");
        assert!(
            error
                .stack
                .as_deref()
                .unwrap_or("")
                .contains("codemode.js:2"),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn formats_stacks_like_v8_without_prelude_frames() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(
            &sandbox,
            "console.log(new Error('inner'));\nthrow new RangeError('outer')",
        )
        .await;
        let error = error_of(&result);
        let stack = error.stack.as_deref().unwrap_or("");
        assert!(stack.starts_with("RangeError: outer\n    at "), "{stack}");
        assert!(stack.contains("codemode.js:2"), "{stack}");
        assert!(!stack.contains("codemode-prelude.js"), "{stack}");
        match &result.output()[0] {
            CodemodeOutputItem::Text { text, .. } => {
                assert!(text.starts_with("Error: inner\n    at "), "{text}");
                assert!(text.contains("codemode.js:1"), "{text}");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(
            !serde_json::to_string(result.output())
                .unwrap_or_default()
                .contains("codemode-prelude.js")
        );
    }
}

#[tokio::test]
async fn preserves_script_visible_and_reported_stack_text() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(
            &sandbox,
            concat!(
                "const error = new Error('engine');\n",
                "text(error.stack);\n",
                "console.log(error);\n",
                "Error.prepareStackTrace = () => 'custom\\n\\n    at ignored (codemode-prelude.js:1)\\n    at external';\n",
                "throw new Error('custom stack');",
            ),
        )
        .await;
        let error = error_of(&result);
        assert_eq!(
            error.stack.as_deref(),
            Some("Error: custom stack\ncustom\n    at external")
        );
        assert_eq!(
            result.output(),
            [
                CodemodeOutputItem::text(
                    "    at <anonymous> (codemode.js:1:33)\n    at run (codemode-prelude.js:442:15)\n",
                ),
                CodemodeOutputItem::console("Error: engine\n    at <anonymous> (codemode.js:1:33)"),
            ],
        );
    }
}

#[tokio::test]
async fn preserves_frames_when_the_script_exhausts_its_stack() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(&sandbox, "\nfunction loop() { return loop(); }\nloop();").await;
        let error = error_of(&result);
        let expected = format!(
            "RangeError: Maximum call stack size exceeded{}",
            "\n    at loop (codemode.js:2:26)".repeat(10)
        );
        assert_eq!(
            error.stack.as_deref(),
            Some(expected.as_str()),
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn reports_non_error_throws() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(&sandbox, "throw { code: 7 }").await;
        let error = error_of(&result);
        assert_eq!(error.kind, pixy_codemode::CodemodeErrorKind::Script);
        assert_eq!(error.message, "{\"code\":7}");
    }
}

#[tokio::test]
async fn reports_a_non_serializable_return_value_as_a_script_error() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(&sandbox, "return 10n").await;
        let error = error_of(&result);
        assert_eq!(error.kind, pixy_codemode::CodemodeErrorKind::Script);
        assert_eq!(error.name.as_deref(), Some("TypeError"));
    }
}

#[tokio::test]
async fn exposes_tools_as_async_functions_and_records_calls() {
    for backend in Backend::ALL {
        let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let recorder = seen.clone();
        let add = CodemodeTool::sync("add", move |args| {
            let args = args.unwrap_or(Value::Null);
            recorder.lock().push(args.clone());
            let a = args["a"].as_i64().unwrap_or(0);
            let b = args["b"].as_i64().unwrap_or(0);
            Ok(Some(json!({ "sum": a + b })))
        });
        let sandbox = create_with_tools(backend, vec![add]);
        let result = run(
            &sandbox,
            "const first = await tools.add({ a: 1, b: 2 });
             const second = await tools.add({ a: first.sum, b: 10 });
             return second.sum;",
        )
        .await;
        assert_eq!(value_of(&result), json!(13), "{backend:?}");
        assert_eq!(
            *seen.lock(),
            vec![json!({ "a": 1, "b": 2 }), json!({ "a": 3, "b": 10 })]
        );
        let calls: Vec<_> = result
            .calls()
            .iter()
            .map(|call| (call.name.clone(), call.status))
            .collect();
        assert_eq!(
            calls,
            [
                ("add".to_owned(), pixy_codemode::CodemodeCallStatus::Ok),
                ("add".to_owned(), pixy_codemode::CodemodeCallStatus::Ok)
            ]
        );
        assert!(result.calls().iter().all(|call| call.duration_ms >= 0.0));
    }
}

#[tokio::test]
async fn runs_concurrent_calls_and_lists_tool_names() {
    for backend in Backend::ALL {
        let delay = CodemodeTool::asynchronous("delay", |args, _| async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok(args)
        });
        let sandbox = create_with_tools(backend, vec![echo(), delay]);
        let result = run(
            &sandbox,
            "const [a, b, c] = await Promise.all([tools.delay(1), tools.delay(2), tools.echo(3)]);
             return { values: [a, b, c], names: Object.keys(tools) };",
        )
        .await;
        assert_eq!(
            value_of(&result),
            json!({ "values": [1, 2, 3], "names": ["echo", "delay"] }),
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn exposes_tools_under_normalized_identifiers_and_lists_them_in_all_tools() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(
            backend,
            vec![
                CodemodeTool::sync("my-tool", |_| Ok(Some(json!("dash"))))
                    .with_description("Dashes"),
                CodemodeTool::sync("my_tool", |_| Ok(Some(json!("underscore"))))
                    .with_description("Shadowed"),
                CodemodeTool::sync("mcp__docs__search", |_| Ok(Some(json!("mcp")))),
            ],
        );
        let result = run(
            &sandbox,
            "try { ALL_TOOLS.push({}); } catch {}
             return {
                all: ALL_TOOLS,
                calls: [await tools.my_tool(), await tools[\"my-tool\"](), await tools.mcp__docs__search()],
             };",
        )
        .await;
        assert_eq!(
            value_of(&result),
            json!({
                "all": [
                    { "name": "my_tool", "description": "Dashes" },
                    { "name": "mcp__docs__search", "description": "" }
                ],
                "calls": ["dash", "dash", "mcp"]
            }),
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn passes_undefined_arguments_and_results_through() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![CodemodeTool::sync("noop", Ok)]);
        let result = run(
            &sandbox,
            "return [await tools.noop(), await tools.noop(null)]",
        )
        .await;
        assert_eq!(value_of(&result), json!([null, null]), "{backend:?}");
    }
}

#[tokio::test]
async fn turns_tool_errors_into_catchable_errors_in_the_script() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(
            backend,
            vec![CodemodeTool::sync("fail", |_| {
                Err("tool exploded".to_owned())
            })],
        );
        let result = run(
            &sandbox,
            "try {
                await tools.fail();
                return \"no error\";
             } catch (error) {
                return { isError: error instanceof Error, message: error.message };
             }",
        )
        .await;
        assert_eq!(
            value_of(&result),
            json!({ "isError": true, "message": "tool exploded" }),
            "{backend:?}"
        );
        assert_eq!(result.calls()[0].name, "fail");
        assert_eq!(
            result.calls()[0].status,
            pixy_codemode::CodemodeCallStatus::Error
        );
    }
}

#[tokio::test]
async fn rejects_calls_to_unknown_tools() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(&sandbox, "return await tools.missing()").await;
        let error = error_of(&result);
        assert_eq!(error.kind, pixy_codemode::CodemodeErrorKind::Script);
        assert_eq!(error.name.as_deref(), Some("TypeError"));
    }
}

#[tokio::test]
async fn aborts_unawaited_calls_when_the_script_returns() {
    for backend in Backend::ALL {
        let aborted = Arc::new(AtomicBool::new(false));
        let flag = aborted.clone();
        let slow = CodemodeTool::asynchronous("slow", move |_, context| {
            let flag = flag.clone();
            async move {
                context.signal.cancelled().await;
                flag.store(true, Ordering::SeqCst);
                Err("aborted".to_owned())
            }
        });
        let sandbox = create_with_tools(backend, vec![slow]);
        let result = run(&sandbox, "tools.slow(); return 'early'").await;
        assert_eq!(value_of(&result), json!("early"), "{backend:?}");
        assert_eq!(result.calls()[0].name, "slow");
        assert_eq!(
            result.calls()[0].status,
            pixy_codemode::CodemodeCallStatus::Cancelled
        );
        wait_until(|| aborted.load(Ordering::SeqCst)).await;
    }
}

#[tokio::test]
async fn names_close_matches_when_a_script_reads_a_tool_that_does_not_exist() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(
            backend,
            vec![
                echo(),
                CodemodeTool::sync("web-search", |_| Ok(Some(json!("")))),
            ],
        );
        let attempt = |expression: &'static str| {
            let sandbox = sandbox.clone();
            async move {
                let result = run(&sandbox, &format!("return {expression};")).await;
                match result.error() {
                    Some(error) => json!(error.message),
                    None => value_of(&result),
                }
            }
        };
        assert_eq!(
            attempt("tools.Echo").await,
            json!(
                "tools.Echo does not exist. Did you mean tools.echo? ALL_TOOLS lists every tool; searchTools(query) finds tools by topic. Check for a member with \"Echo\" in tools."
            ),
            "{backend:?}"
        );
        assert!(
            attempt("tools.websearch")
                .await
                .as_str()
                .unwrap_or("")
                .contains("Did you mean tools.web_search?")
        );
        assert!(
            attempt("tools.nothing")
                .await
                .as_str()
                .unwrap_or("")
                .contains("Available: echo, web_search.")
        );
        assert_eq!(
            attempt("['echo' in tools, 'nothing' in tools, String(tools.toString), JSON.stringify(tools)]").await,
            json!([true, false, "undefined", "{}"])
        );
    }
}

#[tokio::test]
async fn supports_register_and_unregister_between_executions() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        sandbox.register_tool(echo()).expect("register");
        let error = sandbox.register_tool(echo()).expect_err("duplicate");
        assert!(error.message.contains("already registered"), "{error}");
        let names: Vec<String> = sandbox.tools().into_iter().map(|tool| tool.name).collect();
        assert_eq!(names, ["echo"]);
        assert_eq!(
            value_of(&run(&sandbox, "return await tools.echo('a')").await),
            json!("a")
        );
        assert!(sandbox.unregister_tool("echo"));
        assert_eq!(
            value_of(&run(&sandbox, "return 'echo' in tools").await),
            json!(false)
        );
    }
}

fn store_options(store: Value) -> CodemodeExecuteOptions {
    CodemodeExecuteOptions {
        store: store.as_object().cloned(),
        ..CodemodeExecuteOptions::default()
    }
}

#[tokio::test]
async fn reads_the_snapshot_and_reports_writes() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = sandbox
            .execute(
                "const seen = load(\"counter\");
                 store(\"counter\", seen + 1);
                 store(\"list\", [1, { a: null }]);
                 store(\"old\", undefined);
                 return [seen, load(\"counter\"), load(\"missing\"), load(\"old\")];",
                store_options(json!({ "counter": 41, "old": "x" })),
            )
            .await
            .expect("execute");
        assert_eq!(
            value_of(&result),
            json!([41, 42, null, null]),
            "{backend:?}"
        );
        let writes = result.store_writes().expect("writes");
        assert_eq!(writes.set.get("counter"), Some(&json!(42)));
        assert_eq!(writes.set.get("list"), Some(&json!([1, { "a": null }])));
        assert_eq!(writes.delete, ["old"]);
    }
}

#[tokio::test]
async fn returns_copies_so_mutating_a_loaded_value_does_not_change_the_store() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = sandbox
            .execute(
                "const value = load(\"obj\"); value.a = 2; const kept = { b: 1 }; store(\"kept\", kept); kept.b = 2;
                 return [load(\"obj\").a, load(\"kept\").b];",
                store_options(json!({ "obj": { "a": 1 } })),
            )
            .await
            .expect("execute");
        assert_eq!(value_of(&result), json!([1, 1]), "{backend:?}");
        assert_eq!(
            result.store_writes().expect("writes").set.get("kept"),
            Some(&json!({ "b": 1 }))
        );
    }
}

#[tokio::test]
async fn rejects_invalid_keys_values_and_oversized_writes_inside_the_script() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(
            &sandbox,
            r#"
            const attempt = (fn) => { try { fn(); return "ok"; } catch (error) { return error.name; } };
            return [
                attempt(() => store(1, "x")),
                attempt(() => load({})),
                attempt(() => store("fn", () => 1)),
                attempt(() => store("big", "x".repeat(300 * 1024))),
                attempt(() => { for (let i = 0; i < 8; i++) store("k" + i, "x".repeat(200 * 1024)); }),
            ];
        "#,
        )
        .await;
        assert_eq!(
            value_of(&result),
            json!([
                "TypeError",
                "TypeError",
                "TypeError",
                "RangeError",
                "RangeError"
            ]),
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn explains_oversized_writes() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(&sandbox, "store(\"img\", \"x\".repeat(300 * 1024));").await;
        let error = error_of(&result);
        assert!(
            error
                .message
                .contains("store(\"img\") value has 307202 characters of JSON"),
            "{}",
            error.message
        );
        assert!(error.message.contains("Show images with image()"));
    }
}

#[tokio::test]
async fn reserves_builtin_global_roots_and_accepts_other_names() {
    for backend in Backend::ALL {
        let register = |name: &str| {
            try_create(
                backend,
                CodemodeSandboxBaseOptions {
                    globals: vec![CodemodeTool::sync(name, |_| Ok(None))],
                    ..CodemodeSandboxBaseOptions::default()
                },
            )
        };
        for root in [
            "tools",
            "ALL_TOOLS",
            "console",
            "text",
            "image",
            "exit",
            "globalThis",
            "store",
            "load",
        ] {
            for name in [root.to_owned(), format!("{root}.member")] {
                let error = register(&name)
                    .err()
                    .unwrap_or_else(|| panic!("{backend:?} accepted {name}"));
                assert_eq!(error.message, format!("Invalid global name \"{name}\""));
            }
        }
        for name in ["toolshed", "custom.tools"] {
            assert!(register(name).is_ok(), "{backend:?} rejected {name}");
        }
    }
}

#[tokio::test]
async fn exposes_globals_as_top_level_functions_without_recording_them_as_calls() {
    for backend in Backend::ALL {
        let seen: Arc<Mutex<Vec<Option<Value>>>> = Arc::new(Mutex::new(Vec::new()));
        let recorder = seen.clone();
        let sandbox = create(
            backend,
            CodemodeSandboxBaseOptions {
                tools: vec![echo()],
                globals: vec![CodemodeTool::sync("attach", move |args| {
                    recorder.lock().push(args);
                    Ok(None)
                })],
                timeout_ms: Some(10_000.0),
                ..CodemodeSandboxBaseOptions::default()
            },
        );
        let result = run(
            &sandbox,
            "await attach({ ref: 1 });
             attach(\"not awaited\");
             return [typeof attach, typeof globalThis.attach, await tools.echo(2)];",
        )
        .await;
        assert_eq!(
            value_of(&result),
            json!(["function", "function", 2]),
            "{backend:?}"
        );
        let names: Vec<&str> = result
            .calls()
            .iter()
            .map(|call| call.name.as_str())
            .collect();
        assert_eq!(names, ["echo"]);
        assert_eq!(
            *seen.lock(),
            vec![Some(json!({ "ref": 1 })), Some(json!("not awaited"))]
        );
    }
}

#[tokio::test]
async fn groups_namespaced_globals_and_spreads_arguments_on_request() {
    for backend in Backend::ALL {
        let seen: Arc<Mutex<Vec<Option<Value>>>> = Arc::new(Mutex::new(Vec::new()));
        let recorder = seen.clone();
        let sandbox = create(
            backend,
            CodemodeSandboxBaseOptions {
                globals: vec![
                    CodemodeTool::sync("models.list", move |args| {
                        recorder.lock().push(args);
                        Ok(None)
                    })
                    .with_spread(true),
                    CodemodeTool::sync("models.first", Ok),
                ],
                timeout_ms: Some(10_000.0),
                ..CodemodeSandboxBaseOptions::default()
            },
        );
        let result = run(
            &sandbox,
            "await models.list(\"classifier\", undefined, 3);
             await models.list();
             try { models.extra = 1; } catch {}
             return [Object.keys(models), await models.first(\"a\", \"ignored\"), \"extra\" in models];",
        )
        .await;
        assert_eq!(
            value_of(&result),
            json!([["list", "first"], "a", false]),
            "{backend:?}"
        );
        assert_eq!(
            *seen.lock(),
            vec![Some(json!(["classifier", null, 3])), Some(json!([]))]
        );
    }
}

#[tokio::test]
async fn names_the_members_of_a_namespace_when_a_script_reads_one_that_does_not_exist() {
    for backend in Backend::ALL {
        let sandbox = create(
            backend,
            CodemodeSandboxBaseOptions {
                globals: vec![
                    CodemodeTool::sync("models.classify", |_| Ok(None)),
                    CodemodeTool::sync("models.generateImages", |_| Ok(None)),
                ],
                ..CodemodeSandboxBaseOptions::default()
            },
        );
        let result = run(&sandbox, "await models.generateImage();").await;
        assert_eq!(
            error_of(&result).message,
            "models.generateImage does not exist. Did you mean models.generateImages? Check for a member with \"generateImage\" in models.",
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn rejects_invalid_and_reserved_global_names() {
    for backend in Backend::ALL {
        let make = |names: &[&str]| {
            try_create(
                backend,
                CodemodeSandboxBaseOptions {
                    globals: names
                        .iter()
                        .map(|name| CodemodeTool::sync(*name, |_| Ok(None)))
                        .collect(),
                    ..CodemodeSandboxBaseOptions::default()
                },
            )
            .err()
        };
        for name in ["a.b.c", "a.", ".a", "tools.x", "store.x", "a.not-valid"] {
            let error = make(&[name]).unwrap_or_else(|| panic!("{name} accepted"));
            assert!(error.message.contains("Invalid global"), "{name}: {error}");
        }
        let error = make(&["models", "models.list"]).expect("conflict");
        assert!(
            error.message.contains("conflicts with the namespace"),
            "{error}"
        );
        for name in ["not-valid", "tools", "console"] {
            let error = make(&[name]).expect("invalid");
            assert!(error.message.contains("Invalid global"), "{name}: {error}");
        }
    }
}

#[tokio::test]
async fn terminates_a_synchronous_infinite_loop_on_timeout() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let started = Instant::now();
        let result = sandbox
            .execute(
                "while (true) {}",
                CodemodeExecuteOptions {
                    timeout_ms: Some(200.0),
                    ..CodemodeExecuteOptions::default()
                },
            )
            .await
            .expect("execute");
        assert_eq!(
            error_of(&result).kind,
            pixy_codemode::CodemodeErrorKind::Timeout,
            "{backend:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5), "{backend:?}");
    }
}

#[tokio::test]
async fn runs_without_a_deadline_when_timeout_is_infinity() {
    for backend in Backend::ALL {
        let wait = CodemodeTool::asynchronous("wait", |_, _| async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok(Some(json!("late")))
        });
        let sandbox = create_with_tools(backend, vec![wait]);
        let result = sandbox
            .execute(
                "return await tools.wait()",
                CodemodeExecuteOptions {
                    timeout_ms: Some(f64::INFINITY),
                    ..CodemodeExecuteOptions::default()
                },
            )
            .await
            .expect("execute");
        assert_eq!(value_of(&result), json!("late"), "{backend:?}");
    }
}

#[tokio::test]
async fn fails_a_script_that_waits_on_a_promise_nothing_can_settle() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![echo()]);
        let options = || CodemodeExecuteOptions {
            timeout_ms: Some(f64::INFINITY),
            ..CodemodeExecuteOptions::default()
        };
        let result = sandbox
            .execute(
                "await tools.echo(1); await new Promise(() => {}); return 'never'",
                options(),
            )
            .await
            .expect("execute");
        let error = error_of(&result);
        assert_eq!(
            error.kind,
            pixy_codemode::CodemodeErrorKind::Script,
            "{backend:?}"
        );
        assert!(
            error.message.contains("can never settle"),
            "{}",
            error.message
        );
        let returned = sandbox
            .execute("tools.echo(2); return 'early'", options())
            .await
            .expect("execute");
        assert_eq!(value_of(&returned), json!("early"), "{backend:?}");
    }
}

#[tokio::test]
async fn terminates_a_microtask_spinning_loop_on_timeout() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = sandbox
            .execute(
                "while (true) await null",
                CodemodeExecuteOptions {
                    timeout_ms: Some(200.0),
                    ..CodemodeExecuteOptions::default()
                },
            )
            .await
            .expect("execute");
        assert_eq!(
            error_of(&result).kind,
            pixy_codemode::CodemodeErrorKind::Timeout,
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn aborts_via_signal_and_cancels_in_flight_calls() {
    for backend in Backend::ALL {
        let tool_signal: Arc<Mutex<Option<pixy_codemode::AbortSignal>>> =
            Arc::new(Mutex::new(None));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (signal_slot, counter) = (tool_signal.clone(), calls.clone());
        let hang = CodemodeTool::asynchronous("hang", move |_, context| {
            *signal_slot.lock() = Some(context.signal);
            counter.fetch_add(1, Ordering::SeqCst);
            std::future::pending::<Result<Option<Value>, String>>()
        });
        let sandbox = create_with_tools(backend, vec![hang]);
        let first = {
            let sandbox = sandbox.clone();
            tokio::spawn(async move {
                sandbox
                    .execute(
                        "await tools.hang(); return 'never'",
                        CodemodeExecuteOptions::default(),
                    )
                    .await
            })
        };
        wait_until(|| calls.load(Ordering::SeqCst) >= 1).await;
        let controller = AbortController::new();
        controller.abort(Some("user cancelled".to_owned()));
        let result = sandbox
            .execute(
                "await tools.hang()",
                CodemodeExecuteOptions {
                    signal: Some(controller.signal()),
                    ..CodemodeExecuteOptions::default()
                },
            )
            .await
            .expect("execute");
        let error = error_of(&result);
        assert_eq!(
            error.kind,
            pixy_codemode::CodemodeErrorKind::Aborted,
            "{backend:?}"
        );
        assert_eq!(error.message, "user cancelled");

        let second = AbortController::new();
        let before = calls.load(Ordering::SeqCst);
        let pending = {
            let sandbox = sandbox.clone();
            let signal = second.signal();
            tokio::spawn(async move {
                sandbox
                    .execute(
                        "await tools.hang(); return 'never'",
                        CodemodeExecuteOptions {
                            signal: Some(signal),
                            ..CodemodeExecuteOptions::default()
                        },
                    )
                    .await
            })
        };
        wait_until(|| calls.load(Ordering::SeqCst) > before).await;
        second.abort(None);
        let aborted = pending.await.expect("join").expect("execute");
        assert_eq!(
            error_of(&aborted).kind,
            pixy_codemode::CodemodeErrorKind::Aborted
        );
        assert_eq!(aborted.calls()[0].name, "hang");
        assert_eq!(
            aborted.calls()[0].status,
            pixy_codemode::CodemodeCallStatus::Cancelled
        );
        let signal = tool_signal.lock().clone().expect("signal");
        wait_until(|| signal.aborted()).await;

        sandbox.close().await;
        let closed = first.await.expect("join").expect("execute");
        let error = error_of(&closed);
        assert_eq!(
            error.kind,
            pixy_codemode::CodemodeErrorKind::Aborted,
            "{backend:?}"
        );
        assert_eq!(error.message, "Sandbox closed");
    }
}

#[tokio::test]
async fn fails_a_script_whose_output_passes_the_limits_even_if_it_catches_the_error() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        for print in [
            "text(s)",
            "console.log(s)",
            "image(\"data:image/png;base64,\" + p)",
        ] {
            let code = "
                const s = \"x\".repeat(1 << 20);
                const p = \"iVBORw0KGgoA\" + \"A\".repeat(1 << 20);
                for (;;) { try { PRINT; } catch {} }
            "
            .replace("PRINT", print);
            let result = run(&sandbox, &code).await;
            let error = error_of(&result);
            assert_eq!(
                error.kind,
                pixy_codemode::CodemodeErrorKind::Script,
                "{backend:?} {print}"
            );
            assert_eq!(error.name.as_deref(), Some("RangeError"));
            assert!(
                error.message.contains("script output exceeded"),
                "{}",
                error.message
            );
            let chars: usize = result.output().iter().map(CodemodeOutputItem::chars).sum();
            assert!(chars <= MAX_OUTPUT_CHARS, "{chars}");
            assert!(chars > MAX_OUTPUT_CHARS - (2 << 20), "{chars}");
        }
        let empty = run(&sandbox, "for (;;) text(\"\");").await;
        assert_eq!(
            error_of(&empty).name.as_deref(),
            Some("RangeError"),
            "{backend:?}"
        );
        assert_eq!(empty.output().len(), MAX_OUTPUT_ITEMS);
    }
}

#[tokio::test]
async fn rejects_execute_after_close() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        sandbox.close().await;
        let error = sandbox
            .execute("return 1", CodemodeExecuteOptions::default())
            .await
            .expect_err("closed");
        assert!(error.message.contains("closed"), "{error}");
    }
}

#[tokio::test]
async fn runs_executions_in_parallel_without_sharing_state() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let results = futures::future::join_all([
            run(
                &sandbox,
                "globalThis.shared = 'a'; await null; return globalThis.shared",
            ),
            run(
                &sandbox,
                "globalThis.shared = 'b'; await null; return globalThis.shared",
            ),
            run(&sandbox, "return typeof globalThis.shared"),
        ])
        .await;
        let values: Vec<Value> = results.iter().map(value_of).collect();
        assert_eq!(
            values,
            [json!("a"), json!("b"), json!("undefined")],
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn turns_deep_recursion_into_a_catchable_range_error() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(
            &sandbox,
            "let depth = 0;
             function dive() { depth++; dive(); }
             try { dive(); } catch (error) { return [error.name, depth > 1000]; }",
        )
        .await;
        assert_eq!(
            value_of(&result),
            json!(["RangeError", true]),
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn has_no_host_globals() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(
            &sandbox,
            "return [
                typeof process, typeof require, typeof module, typeof setTimeout, typeof fetch,
                typeof WebAssembly, typeof std, typeof os, typeof globalThis.constructor,
            ]",
        )
        .await;
        assert_eq!(
            value_of(&result),
            json!([
                "undefined",
                "undefined",
                "undefined",
                "undefined",
                "undefined",
                "undefined",
                "undefined",
                "undefined",
                "function"
            ]),
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn keeps_eval_and_function_inside_the_vm() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![echo()]);
        let result = run(
            &sandbox,
            "return [
                eval(\"typeof process\"),
                new Function(\"return typeof process\")(),
                tools.echo.constructor(\"return typeof require\")(),
                (async () => {}).constructor(\"return typeof setTimeout\")() instanceof Promise,
            ];",
        )
        .await;
        assert_eq!(
            value_of(&result),
            json!(["undefined", "undefined", "undefined", true]),
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn rejects_dynamic_import() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(
            &sandbox,
            "try { await import(\"node:fs\"); return \"imported\"; } catch (error) { return error.constructor.name; }",
        )
        .await;
        assert!(result.is_ok(), "{backend:?}: {result:?}");
        assert_ne!(value_of(&result), json!("imported"), "{backend:?}");
    }
}

#[tokio::test]
async fn ignores_patches_to_built_ins_and_built_in_globals() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![echo()]);
        let result = run(
            &sandbox,
            "Array.prototype.toJSON = () => null;
             Object.prototype.toJSON = () => 5;
             Promise.prototype.then = () => {};
             Map.prototype.get = () => undefined;
             globalThis.JSON = { stringify: () => \"x\", parse: () => \"x\" };
             store(\"k\", [1]);
             return [await tools.echo([2]), JSON.stringify({ a: 1 })];",
        )
        .await;
        assert_eq!(value_of(&result), json!([[2], "{\"a\":1}"]), "{backend:?}");
        assert_eq!(
            result.store_writes().expect("writes").set.get("k"),
            Some(&json!([1]))
        );
    }
}

#[tokio::test]
async fn freezes_intrinsics_that_are_only_reachable_from_instances() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(
            &sandbox,
            "return [
                Object.getPrototypeOf(function* () {}).prototype,
                Object.getPrototypeOf(async function () {}),
                Object.getPrototypeOf(Int8Array).prototype,
                Object.getPrototypeOf([][Symbol.iterator]()),
                Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]())),
                Object.getPrototypeOf(new Map()[Symbol.iterator]()),
                Object.getPrototypeOf(/a/[Symbol.matchAll](\"\")),
            ].every((object) => Object.isFrozen(object));",
        )
        .await;
        assert_eq!(value_of(&result), json!(true), "{backend:?}");
    }
}

#[tokio::test]
async fn still_lets_instances_override_properties_of_frozen_prototypes() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(
            &sandbox,
            r#"
            const object = {};
            object.toString = () => "custom";
            function Legacy() {}
            Legacy.prototype = Object.create(Error.prototype);
            Legacy.prototype.constructor = Legacy;
            const bare = new Error();
            bare.message = "set later";
            class MyError extends Error {
                constructor(message) {
                    super(message);
                    this.name = "MyError";
                }
            }
            let patched = "silent";
            try { Error.prototype.name = "Patched"; } catch (error) { patched = error.constructor.name; }
            return [String(object), new Legacy().constructor === Legacy, bare.message, new MyError("x").name, Error.prototype.name, patched];
        "#,
        )
        .await;
        assert_eq!(
            value_of(&result),
            json!(["custom", true, "set later", "MyError", "Error", "TypeError"]),
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn reports_errors_whose_name_or_message_is_not_a_string() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![]);
        let result = run(
            &sandbox,
            "const error = new Error('x'); error.message = 42; throw error;",
        )
        .await;
        let error = error_of(&result);
        assert_eq!(
            error.kind,
            pixy_codemode::CodemodeErrorKind::Script,
            "{backend:?}"
        );
        assert_eq!(error.name.as_deref(), Some("Error"));
        assert_eq!(error.message, "42");
    }
}

#[tokio::test]
async fn keeps_tools_and_console_frozen() {
    for backend in Backend::ALL {
        let sandbox = create_with_tools(backend, vec![echo()]);
        let result = run(
            &sandbox,
            "try { tools.echo = () => 'nope'; } catch {}
             try { tools.extra = () => 'nope'; } catch {}
             try { globalThis.tools = null; } catch {}
             return [\"extra\" in tools, await tools.echo('still')];",
        )
        .await;
        assert_eq!(value_of(&result), json!([false, "still"]), "{backend:?}");
    }
}

struct RawLauncher;

struct NoopChannel;

impl VmChannel for NoopChannel {
    fn post(&self, _message: pixy_codemode::runtime::protocol::HostToWorkerMessage) {}

    fn stop(&self) -> futures::future::BoxFuture<'static, ()> {
        Box::pin(std::future::ready(()))
    }
}

impl VmLauncher for RawLauncher {
    fn launch(
        &self,
        data: VmStartData,
        events: VmEvents,
    ) -> futures::future::BoxFuture<'static, Result<Arc<dyn VmChannel>, String>> {
        Box::pin(async move {
            let parsed: Value =
                serde_json::from_str(&data.code).map_err(|error| error.to_string())?;
            let messages = match parsed {
                Value::Array(messages) => messages,
                single => vec![single],
            };
            for message in messages {
                events.raw_message(message);
            }
            Ok(Arc::new(NoopChannel) as Arc<dyn VmChannel>)
        })
    }
}

#[tokio::test]
async fn reports_a_broken_bridge_as_a_sandbox_error() {
    let cases: [(Value, &str); 7] = [
        (
            json!({ "type": "done", "ok": true, "value": "1", "writes": "null" }),
            "store writes are not an array",
        ),
        (
            json!({ "type": "done", "ok": true, "value": "1", "writes": "[1]" }),
            "store writes contain a malformed entry",
        ),
        (
            json!({ "type": "done", "ok": true, "value": "1", "writes": "[[\"k\", \"{\"]]" }),
            "store value for \"k\" is not valid JSON",
        ),
        (
            json!({ "type": "done", "ok": true, "value": "{", "writes": "[]" }),
            "return value is not valid JSON",
        ),
        (
            json!({ "type": "done", "ok": false, "error": "5" }),
            "script error is not an object",
        ),
        (
            json!({ "type": "done", "ok": false, "error": "{}" }),
            "script error is malformed",
        ),
        (
            json!({ "type": "nonsense" }),
            "unknown message from the worker",
        ),
    ];
    for (message, reason) in cases {
        let sandbox =
            CodemodeSandboxBase::new(CodemodeSandboxBaseOptions::default(), Arc::new(RawLauncher))
                .expect("sandbox");
        let result = run(&sandbox, &message.to_string()).await;
        let error = error_of(&result);
        assert_eq!(
            error.kind,
            pixy_codemode::CodemodeErrorKind::Sandbox,
            "{message}"
        );
        assert!(
            error
                .message
                .contains(&format!("Sandbox bridge broken: {reason}")),
            "{message}: {}",
            error.message
        );
    }
}

#[tokio::test]
async fn texts_of_output_are_in_order() {
    let sandbox = create_with_tools(Backend::Worker, vec![]);
    let result = run(&sandbox, "text('a'); console.log('b'); text('c')").await;
    assert_eq!(texts(&result), ["a", "b", "c"]);
}
