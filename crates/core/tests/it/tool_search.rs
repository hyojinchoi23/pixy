use pixy_core::core::extensions::ToolNamespace;
use pixy_core::extensions::tool_search::tool::{
    Bm25Ranker, ToolRanker, ToolSearchDocument, create_tool_search_document, tokenize,
};
use serde_json::{Value, json};

fn document(name: &str, description: &str, properties: Value) -> ToolSearchDocument {
    create_tool_search_document(
        name,
        description,
        &json!({ "type": "object", "properties": properties }),
        None,
    )
}

fn tokens(text: &str) -> Vec<String> {
    tokenize(text)
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn splits_camel_case_and_snake_case_drops_stop_words_and_folds_plurals() {
    assert_eq!(
        tokens("listIssues for the GitHub_repo"),
        strings(&["list", "issue", "git", "hub", "repo"])
    );
    assert_eq!(
        tokens("searches queries HTTPServer"),
        strings(&["search", "query", "http", "server"])
    );
    assert_eq!(
        tokens("repo.issues/search:queries"),
        strings(&["repo", "issue", "search", "query"])
    );
}

#[test]
fn segments_unicode_words_in_chinese() {
    assert_eq!(tokens("搜索仓库问题"), strings(&["搜索", "仓库", "问题"]));
}

#[test]
fn segments_unicode_words_in_japanese() {
    assert_eq!(tokens("文書を検索"), strings(&["文書", "を", "検索"]));
}

#[test]
fn segments_unicode_words_in_korean() {
    assert_eq!(tokens("문서 검색"), strings(&["문서", "검색"]));
}

#[test]
fn segments_unicode_words_in_thai() {
    assert_eq!(tokens("ค้นหาเอกสาร"), strings(&["ค้นหา", "เอกสาร"]));
}

#[test]
fn segments_unicode_words_in_russian() {
    assert_eq!(
        tokens("Поиск документов"),
        strings(&["поиск", "документов"])
    );
}

#[test]
fn segments_unicode_words_in_arabic() {
    assert_eq!(
        tokens("البحث عن الملفات"),
        strings(&["البحث", "عن", "الملفات"])
    );
}

#[test]
fn segments_unicode_words_in_hindi() {
    assert_eq!(tokens("फ़ाइल खोजें"), strings(&["फ़ाइल", "खोजें"]));
}

#[test]
fn segments_unicode_words_in_french() {
    assert_eq!(tokens("Éléments cafés"), strings(&["éléments", "cafés"]));
}

#[test]
fn preserves_non_ascii_words_and_splits_mixed_language_identifiers() {
    assert_eq!(
        tokens("搜索GitHub_repoIssues résumé cafés"),
        strings(&["搜索", "git", "hub", "repo", "issue", "résumé", "cafés"])
    );
}

#[test]
fn normalizes_canonically_equivalent_unicode_text() {
    assert_eq!(tokens("CAFÉ cafe\u{0301}"), strings(&["café", "café"]));
}

#[test]
fn ignores_whitespace_punctuation_and_emoji() {
    assert_eq!(tokens(" \t，。!? 😀 "), Vec::<String>::new());
}

fn tools() -> Vec<ToolSearchDocument> {
    vec![
        document(
            "mcp__github__list_issues",
            "List issues in a repository.",
            json!({ "state": { "type": "string", "description": "open or closed" } }),
        ),
        document(
            "mcp__github__create_pull_request",
            "Open a pull request.",
            json!({}),
        ),
        document(
            "mcp__linear__search_issues",
            "Search Linear issues by text.",
            json!({}),
        ),
        document("mcp__docs__search", "Search the documentation.", json!({})),
    ]
}

fn names(matches: &[pixy_core::extensions::tool_search::tool::ToolSearchMatch]) -> Vec<&str> {
    matches.iter().map(|found| found.name.as_str()).collect()
}

#[test]
fn ranks_by_term_relevance_and_respects_the_limit() {
    let documents = tools();
    let ranker = Bm25Ranker::default();
    assert_eq!(
        names(&ranker.rank("issue", &documents, 8)),
        ["mcp__linear__search_issues", "mcp__github__list_issues"]
    );
    assert_eq!(
        ranker.rank("pull requests", &documents, 8)[0].name,
        "mcp__github__create_pull_request"
    );
    assert_eq!(ranker.rank("search", &documents, 1).len(), 1);
    assert_eq!(
        names(&ranker.rank("closed", &documents, 8)),
        ["mcp__github__list_issues"]
    );
}

fn matches_unicode_query(description: &str, query: &str) {
    let mut documents = tools();
    documents.push(document("localized", description, json!({})));
    let found = Bm25Ranker::default().rank(query, &documents, 8);
    assert_eq!(names(&found), ["localized"]);
}

#[test]
fn matches_unicode_queries_against_chinese() {
    matches_unicode_query("搜索仓库问题", "问题");
}

#[test]
fn matches_unicode_queries_against_japanese() {
    matches_unicode_query("文書を検索", "検索");
}

#[test]
fn matches_unicode_queries_against_korean() {
    matches_unicode_query("문서 검색", "검색");
}

#[test]
fn matches_unicode_queries_against_thai() {
    matches_unicode_query("ค้นหาเอกสาร", "เอกสาร");
}

#[test]
fn matches_unicode_queries_against_russian() {
    matches_unicode_query("Поиск документов", "документов");
}

#[test]
fn matches_unicode_queries_against_arabic() {
    matches_unicode_query("البحث عن الملفات", "الملفات");
}

#[test]
fn matches_unicode_queries_against_hindi() {
    matches_unicode_query("फ़ाइल खोजें", "खोजें");
}

#[test]
fn matches_unicode_queries_against_french() {
    matches_unicode_query("Rechercher un café", "cafe\u{0301}");
}

#[test]
fn returns_nothing_for_unknown_or_empty_queries() {
    let documents = tools();
    let ranker = Bm25Ranker::default();
    assert!(ranker.rank("kubernetes", &documents, 8).is_empty());
    assert!(ranker.rank("the", &documents, 8).is_empty());
    assert!(ranker.rank("tickets", &documents, 8).is_empty());
}

#[test]
fn ranks_a_tool_first_when_the_query_is_its_name() {
    let named = vec![
        document(
            "mcp__app__queue_read",
            "Read a queued message of this thread.",
            json!({}),
        ),
        document(
            "mcp__dev-app__thread_read",
            "Read durable state and a paginated timeline from any thread. The default view returns user messages, assistant messages and plans. Continue with afterPosition until hasMore is false.",
            json!({}),
        ),
    ];
    let ranker = Bm25Ranker::default();
    for query in [
        "thread_read",
        "dev_app__thread_read",
        "mcp__dev-app__thread_read",
        "Thread_Read",
        "thread read",
    ] {
        assert_eq!(
            names(&ranker.rank(query, &named, 1)),
            ["mcp__dev-app__thread_read"],
            "{query}"
        );
    }
    assert_eq!(
        names(&ranker.rank("read", &named, 1)),
        ["mcp__app__queue_read"]
    );
}

#[test]
fn ranks_a_name_match_above_mentions_in_descriptions() {
    let documents = vec![
        document(
            "mcp__ci__status",
            "Deploy status: last deploy, deploy log, deploy errors.",
            json!({}),
        ),
        document(
            "mcp__ci__deploy_release",
            "Start a release of the current branch to an environment, run the migrations, switch traffic over, and wait until the new version is live and healthy.",
            json!({}),
        ),
    ];
    assert_eq!(
        names(&Bm25Ranker::default().rank("deploy", &documents, 1)),
        ["mcp__ci__deploy_release"]
    );
}

#[test]
fn ranks_a_tool_first_when_the_query_contains_its_whole_name() {
    let peekaboo = ToolNamespace {
        name: "mcp__peekaboo".to_owned(),
        aliases: Vec::new(),
        description: None,
        instructions: Some("Peekaboo controls macOS apps by app name.".to_owned()),
    };
    let entries = [
        (
            "mcp__peekaboo__see",
            "Capture the app window of the peekaboo app and describe the app.",
        ),
        ("mcp__peekaboo__menu", "Click a menu item of an app."),
        (
            "mcp__peekaboo__app",
            "Launch, quit, relaunch, focus, hide, or switch applications. Targets an application by name, bundle identifier, or process ID, and can wait until it is ready.",
        ),
        (
            "mcp__app__queue_read",
            "Read a queued message of this thread.",
        ),
        (
            "mcp__dev-app__thread_read",
            "Read durable state and a paginated timeline from any thread. The default view returns user messages, assistant messages and plans.",
        ),
    ];
    let documents: Vec<ToolSearchDocument> = entries
        .iter()
        .map(|(name, description)| {
            create_tool_search_document(
                name,
                description,
                &json!({ "type": "object", "properties": {} }),
                name.starts_with("mcp__peekaboo__").then_some(&peekaboo),
            )
        })
        .collect();
    let ranker = Bm25Ranker::default();
    let first = |query: &str| ranker.rank(query, &documents, 1)[0].name.clone();
    assert_eq!(first("peekaboo app"), "mcp__peekaboo__app");
    assert_eq!(first("open the peekaboo app tool"), "mcp__peekaboo__app");
    assert_eq!(first("read thread_read state"), "mcp__dev-app__thread_read");
    assert_eq!(first("describe window"), "mcp__peekaboo__see");
}

#[test]
fn ranks_a_tool_matching_more_query_terms_first_whatever_the_scores() {
    let documents = vec![
        document(
            "mcp__peekaboo__app",
            "Launch, quit, focus, or switch applications by name or bundle identifier.",
            json!({}),
        ),
        document(
            "mcp__peekaboo__see",
            "Capture the app window and describe the UI elements of the app.",
            json!({}),
        ),
        document(
            "mcp__peekaboo__window",
            "Move, resize, or close a window of an app.",
            json!({}),
        ),
        document(
            "mcp__peekaboo__image",
            "Take a screenshot of the screen, an app, or a window.",
            json!({}),
        ),
    ];
    let ranker = Bm25Ranker::default();
    let first = |query: &str| ranker.rank(query, &documents, 1)[0].name.clone();
    assert_eq!(first("screenshot window"), "mcp__peekaboo__image");
    assert_eq!(first("describe app"), "mcp__peekaboo__see");
    assert_eq!(first("window"), "mcp__peekaboo__window");
}

#[test]
fn includes_the_namespace_in_the_search_text() {
    let namespace = ToolNamespace {
        name: "mcp__x".to_owned(),
        aliases: Vec::new(),
        description: Some("Kubernetes cluster tools".to_owned()),
        instructions: None,
    };
    let document = create_tool_search_document(
        "mcp__x__run",
        "Run it.",
        &json!({ "type": "object", "properties": {} }),
        Some(&namespace),
    );
    let found = Bm25Ranker::default().rank("kubernetes", &[document], 8);
    assert_eq!(names(&found), ["mcp__x__run"]);
}

fn search_text(parameters: Value) -> String {
    create_tool_search_document("mcp__ledger__inspect", "Inspect records", &parameters, None).text
}

#[test]
fn reads_names_and_descriptions_behind_local_references() {
    let text = search_text(json!({
        "type": "object",
        "properties": { "options": { "$ref": "#/$defs/options" } },
        "$defs": {
            "options": {
                "type": "object",
                "properties": { "mode": { "type": "string", "description": "reconciliation" } }
            }
        }
    }));
    assert_eq!(text, "Inspect records options mode reconciliation");
}

#[test]
fn follows_escaped_pointer_segments() {
    let text = search_text(json!({
        "type": "object",
        "properties": { "range": { "$ref": "#/$defs/date~1range" } },
        "$defs": { "date/range": { "description": "fiscal period" } }
    }));
    assert_eq!(text, "Inspect records range fiscal period");
}

#[test]
fn reads_recursive_and_shared_definitions_once() {
    let text = search_text(json!({
        "type": "object",
        "properties": {
            "root": { "$ref": "#/$defs/node" },
            "other": { "$ref": "#/$defs/node" },
            "self": { "$ref": "#" }
        },
        "$defs": {
            "node": {
                "description": "tree node",
                "properties": {
                    "children": { "type": "array", "items": { "$ref": "#/$defs/node" } }
                }
            }
        }
    }));
    assert_eq!(text, "Inspect records root tree node children other self");
}

#[test]
fn leaves_out_unreferenced_definitions_and_remote_or_missing_references() {
    let text = search_text(json!({
        "type": "object",
        "properties": {
            "remote": { "$ref": "https://example.com/schema.json#/$defs/x" },
            "missing": { "$ref": "#/$defs/missing" },
            "malformed": { "$ref": "#/$defs/%E0%A4%A" }
        },
        "$defs": { "unused": { "description": "reconciliation" } }
    }));
    assert_eq!(text, "Inspect records remote missing malformed");
}

#[test]
fn reads_a_definition_once_whatever_uri_spelling_names_it() {
    let text = search_text(json!({
        "type": "object",
        "properties": {
            "first": { "$ref": "#/$defs/Item" },
            "second": { "$ref": "#/%24defs/Item" },
            "third": { "$ref": "#/$defs//Item" }
        },
        "$defs": { "Item": { "description": "ledger item" } }
    }));
    assert_eq!(text, "Inspect records first ledger item second third");
}
