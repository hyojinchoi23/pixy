use super::{NAME_RULE, RULE, scan_source};

#[test]
fn tracks_plain_text_with_error_provenance() {
    let hits = scan_source(
        r#"
        use crate::runtime::request_error_message as display_request_error;

        fn stream_failure(info: Option<&StreamErrorInfo>, message: String) -> bool {
            let text = message.as_str();
            text.contains("missing key") || text.starts_with("unknown provider")
        }

        fn auth_failure(error: &AuthError) -> bool {
            let message: String = display_request_error(error);
            message == "missing key"
        }

        fn string_error(result: Result<(), String>) -> bool {
            result.is_err_and(|detail| detail == "missing key")
        }

        fn incoming_message(message: &str) -> bool {
            message.starts_with("stream")
        }

        fn text_error(error_message: &str) -> bool {
            error_message.starts_with("stream")
        }
        "#,
    )
    .unwrap();
    let reported: Vec<_> = hits
        .iter()
        .map(|hit| (hit.symbol.as_str(), hit.rule))
        .collect();
    assert_eq!(
        reported,
        [
            ("auth_failure", RULE),
            ("stream_failure", RULE),
            ("stream_failure", RULE),
            ("string_error", RULE),
            ("text_error", RULE),
        ],
    );
}

#[test]
fn tracks_err_bindings_aliases_and_references() {
    let hits = scan_source(
        r#"
        mod retry {
            impl Handler {
                fn run(result: Result<(), StreamError>) {
                    match result {
                        Err(e) => {
                            let msg = e.to_string();
                            let normalized = (&msg).as_str().to_ascii_lowercase();
                            if normalized.contains("x") {}
                        }
                        _ => {}
                    }
                }
            }
        }
    "#,
    )
    .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].symbol, "retry::Handler::run");
    assert_eq!(hits[0].line, 9);
}

#[test]
fn tracks_imported_array_comparisons_and_closure_captures() {
    let hits = scan_source(
        r#"
        use crate::wire::TERMINAL_MESSAGES;
        use pixy_ai::types::StreamError as Failure;
        fn retry(err: &Failure) -> bool {
            let msg = err.message.as_str();
            TERMINAL_MESSAGES.contains(&msg)
                || TERMINAL_MESSAGES.iter().any(|text| *text == msg)
        }
    "#,
    )
    .unwrap();
    assert_eq!(hits.len(), 2);
}

#[test]
fn recognizes_multiline_guard_and_normalizes_syntax() {
    let source = r#"
        fn dispatch(result: Result<(), AuthError>) {
            match result {
                Err(error) if error
                    .message
                    .starts_with(
                        "cancelled"
                    ) => {},
                _ => {}
            }
        }
    "#;
    let first = scan_source(source).unwrap();
    let second = scan_source(&source.replace(char::is_whitespace, " ")).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);
    assert_eq!(first[0].syntax, second[0].syntax);
    assert_eq!(first[0].line, 4);
}

#[test]
fn ignores_wire_fields_shadowing_reassignment_and_structured_fields() {
    let hits = scan_source(
        r#"
        fn decide(err: StreamError, wire: WireError, json: serde_json::Value) -> bool {
            let msg = err.message.as_str();
            let msg = wire.message.as_str();
            let mut other = err.to_string();
            other = wire.message.to_owned();
            let mut also = err.message.clone();
            if wire.enabled { also = wire.message.clone(); }
            else { also = String::new(); }
            println!("error: {err}");
            let unused = err.name.starts_with("x");
            msg.contains("a") || other.ends_with("b") || also.contains("c")
                || err.kind == Kind::X || err.code.as_str() == "cancelled"
                || json["message"].as_str() == Some("x")
        }
    "#,
    )
    .unwrap();
    assert!(hits.is_empty(), "{hits:?}");
}

#[test]
fn tracks_format_match_matches_prefix_regex_and_filters() {
    let hits = scan_source(
        r#"
        fn decide(err: &FetchError, re: Regex) -> bool {
            let msg = format!("error: {err}");
            let lower = format!("{}", err.name).to_lowercase();
            let prefix = msg.strip_prefix("x");
            if let Some(detail) = prefix {
                println!("{detail}");
            }
            match lower.as_str() { "x" | "y" => (), _ => () }
            let filtered = ["x", "y"].iter().filter(|text| msg.ends_with(**text)).count();
            matches!(msg.as_str(), "z") || re.is_match(&msg) || filtered > 0
        }
    "#,
    )
    .unwrap();
    assert_eq!(hits.len(), 5, "{hits:?}");
}

#[test]
fn follows_locally_constructed_results_and_nested_diagnostic_fields() {
    let hits = scan_source(
        r#"
        fn decide(services: &AgentSessionServices) -> bool {
            let outcome = async {
                if services.ready { return Ok(()); }
                Err(StreamError::new("x"))
            }.await;
            if let Err(err) = outcome && err.name == "AbortError" { return true; }
            services.diagnostics.iter().any(|diagnostic| diagnostic.message.contains("x"))
        }
    "#,
    )
    .unwrap();
    assert_eq!(hits.len(), 2, "{hits:?}");
}

#[test]
fn counts_identical_comparisons_on_the_same_line() {
    let hits = scan_source(
        r#"
        fn retry(err: StreamError) -> bool { err.name == "x" || err.name == "x" }
    "#,
    )
    .unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].line, hits[1].line);
    assert_eq!(hits[0].syntax, hits[1].syntax);
}

#[test]
fn checks_nested_match_patterns_without_keying_on_arm_bodies() {
    let source = r#"
        fn retry(err: StreamError, code: u8) -> bool {
            match (code, err.name.as_str()) { (1, "x") => true, _ => false }
        }
    "#;
    let first = scan_source(source).unwrap();
    let second = scan_source(&source.replace("=> true", "=> false")).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);
    assert_eq!(first[0].syntax, second[0].syntax);
    assert_eq!(first[0].line, 3);
}

#[test]
fn follows_predicates_bound_before_a_filter_and_text_inside_option_filters() {
    let hits = scan_source(
        r#"
        fn retry(err: StreamError, msg: AssistantMessage) {
            let predicate = |_: &&str| err.message.ends_with("x");
            let _ = ["value"].iter().filter(predicate);
            let _ = msg.error_message.as_deref().filter(|text| text.contains("x"));
        }
    "#,
    )
    .unwrap();
    assert_eq!(hits.len(), 2, "{hits:?}");
}

#[test]
fn checks_prefix_success_with_let_else_and_ne() {
    let hits = scan_source(
        r#"
        fn retry(err: StreamError) -> bool {
            let Some(message) = err.message.strip_prefix("x") else { return false; };
            message.strip_prefix("y") != None
        }
    "#,
    )
    .unwrap();
    assert_eq!(hits.len(), 2, "{hits:?}");
}

#[test]
fn flags_display_checks_used_to_select_values() {
    let hits = scan_source(
        r#"
        fn eager(err: &StreamError) -> Option<Action> {
            err.message.contains("timeout").then_some(Action::Retry)
        }

        fn lazy(err: &StreamError) -> Option<Action> {
            let retry = err.message.contains("timeout");
            retry.then(|| Action::Retry)
        }

        fn associated(err: &StreamError) -> Option<Action> {
            bool::then(err.message.contains("timeout"), || Action::Retry)
        }

        fn qualified(err: &StreamError) -> Option<Action> {
            std::primitive::bool::then_some(err.message.contains("timeout"), Action::Retry)
        }

        fn field(err: &StreamError) -> Flags {
            Flags { retry: err.message.contains("timeout") }
        }

        fn assigned(err: &StreamError, flags: &mut Flags) {
            flags.retry = err.message.contains("timeout");
        }

        fn allowed(err: &StreamError, wire: &WireError) -> Option<Action> {
            let unused = err.message.contains("timeout");
            let _ = wire.message.contains("timeout").then_some(Action::Retry);
            bool::then(err.kind == ErrorKind::Timeout, || Action::Retry)
        }
        "#,
    )
    .unwrap();
    let reported: Vec<_> = hits
        .iter()
        .map(|hit| (hit.symbol.as_str(), hit.rule))
        .collect();
    assert_eq!(
        reported,
        [
            ("assigned", RULE),
            ("associated", RULE),
            ("eager", RULE),
            ("field", RULE),
            ("lazy", RULE),
            ("qualified", RULE),
        ]
    );
}

#[test]
fn flags_fixed_model_checks_in_fields_and_arguments() {
    let hits = scan_source(
        r#"
        fn fields(model: &Model) -> Flags {
            Flags { cache: model.provider == "openai" }
        }

        fn argument(model: &Model) -> Flags {
            build_flags(false, model.api.eq("openai-responses"))
        }

        fn method_argument(builder: Builder, model: &Model) -> Flags {
            builder.cache(model.id.starts_with("gpt-")).build()
        }

        fn allowed(model: &Model, other: &Model, requested: &str) -> Flags {
            build_flags(model.api == other.api, model.provider == requested);
            Flags { cache: model.id == other.id }
        }
        "#,
    )
    .unwrap();
    let reported: Vec<_> = hits
        .iter()
        .map(|hit| (hit.symbol.as_str(), hit.rule))
        .collect();
    assert_eq!(
        reported,
        [
            ("argument", NAME_RULE),
            ("fields", NAME_RULE),
            ("method_argument", NAME_RULE),
        ]
    );
}

#[test]
fn tracks_assistant_message_names() {
    let hits = scan_source(
        r#"
        use pixy_ai::types::AssistantMessage as Reply;
        use crate::wire::AssistantMessage as WireReply;

        fn provider(message: &Reply) -> bool { message.provider == "cerebras" }

        fn api(message: &crate::types::AssistantMessage) -> bool {
            message.api == "openai-responses"
        }

        fn model(Reply { model, .. }: &Reply) -> bool { model.starts_with("gpt-") }

        fn allowed(message: &Reply, model: &Model, wire: &WireReply, input: &str) -> bool {
            message.provider == model.provider || message.api == input
                || message.model == model.id || wire.provider == "cerebras"
        }

        mod unrelated {
            struct AssistantMessage { provider: String }
            fn allowed(message: &AssistantMessage) -> bool { message.provider == "cerebras" }
        }
        "#,
    )
    .unwrap();
    let reported: Vec<_> = hits
        .iter()
        .map(|hit| (hit.symbol.as_str(), hit.rule))
        .collect();
    assert_eq!(
        reported,
        [
            ("api", NAME_RULE),
            ("model", NAME_RULE),
            ("provider", NAME_RULE)
        ]
    );
}

#[test]
fn flags_fixed_model_and_tool_names_in_branches() {
    let hits = scan_source(
        r#"
        mod names {
            pub const PROVIDERS: &[&str] = &["openai", "azure"];
            pub const API: &str = "openai-responses";
        }

        use crate::names::{API, PROVIDERS as SUPPORTED};
        use pixy_ai::types::Model as ChatModel;

        fn literal(candidate: &ChatModel) -> bool {
            candidate.provider == "openai"
        }

        fn imported(candidate: &ChatModel) -> bool {
            SUPPORTED.contains(&candidate.provider.as_str())
        }

        fn pattern(candidate: &ChatModel) -> bool {
            matches!(candidate.api.as_str(), API | "azure-openai-responses")
        }

        fn guard(candidate: &ChatModel, tool: &ToolDefinition) -> bool {
            match Some(tool.name()) {
                Some(name) if
                    candidate
                        .id
                        .starts_with("gpt-")
                    && name == "read" => true,
                _ => false,
            }
        }

        fn alias(candidate: &AnyModel, tool: &AgentTool) -> bool {
            static TOOLS: [&str; 2] = ["bash", "read"];
            const MODEL: &str = "gpt-5.5";
            let model_name = candidate.id();
            let declaration = tool.declaration();
            let ref tool_name = declaration.name;
            let accepted = &TOOLS;
            let expected = MODEL;
            model_name == expected || accepted.contains(&tool_name.as_str())
        }

        fn direct_match(candidate: &Model) -> bool {
            match candidate.api.as_str() {
                crate::names::API | "amazon-bedrock" => true,
                _ => false,
            }
        }

        fn text_methods(candidate: &Model) -> bool {
            let Model { id: alias, .. } = candidate;
            let marker = "-pro";
            let names = ["openai", "anthropic"];
            if alias.strip_prefix("v2-").is_some() && alias.ends_with(marker) {
                names.iter().any(|name| candidate.provider.eq(*name))
            } else {
                alias.contains(marker)
            }
        }

        struct Holder { current: AnyModel }

        impl Holder {
            fn feature(&self) -> Option<u8> {
                match &self.current {
                    AnyModel::Image(model) => (model.api == "image-api").then_some(1),
                    _ => None,
                }
            }
        }
        "#,
    )
    .unwrap();
    let mut counts = std::collections::BTreeMap::new();
    for hit in hits {
        assert_eq!(hit.rule, NAME_RULE);
        *counts.entry(hit.symbol).or_insert(0) += 1;
    }
    assert_eq!(
        counts,
        [
            ("Holder::feature", 1),
            ("alias", 2),
            ("direct_match", 1),
            ("guard", 2),
            ("imported", 1),
            ("literal", 1),
            ("pattern", 1),
            ("text_methods", 4),
        ]
        .into_iter()
        .map(|(symbol, count)| (symbol.to_owned(), count))
        .collect()
    );
}

#[test]
fn allows_registry_identity_user_queries_and_wire_serialization() {
    let hits = scan_source(
        r#"
        use crate::options::ACTIVE_ALLOWLIST;

        fn names(
            first: &Model, second: &Model, tool: &ToolDefinition,
            registry: &Registry, allowed: &[&str], search: &str, wire: &WireTool,
        ) -> bool {
            let provider = first.provider.as_str();
            let name = tool.name();
            let queries = ["fallback", search];
            let _ = serde_json::json!({"provider": provider, "name": name});
            let _ = wire.name == "read";
            registry.get(provider).is_some() && first.id == second.id
                && allowed.contains(&name) && name.contains(search)
                && !queries.contains(&provider)
                && !ACTIVE_ALLOWLIST.contains(&name)
                && raw_identifier(provider)
        }

        fn raw_identifier(provider: &str) -> bool { provider == "openai" }

        fn unused(model: &Model) {
            let _is_openai = model.provider == "openai";
        }

        fn pattern_binding(model: &Model) -> bool {
            let binding = "read";
            matches!(model.id.as_str(), binding)
        }

        use crate::unrelated::Model as WireModel;

        fn different_import(model: &WireModel) -> bool { model.provider == "external" }

        mod unrelated {
            pub(super) struct Model { pub(super) provider: String }
            fn different_type(model: &Model) -> bool { model.provider == "external" }
        }
        "#,
    )
    .unwrap();
    assert!(hits.is_empty(), "{hits:?}");
}
