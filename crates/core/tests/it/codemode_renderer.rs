use pixy_agent::types::AgentToolResult;
use pixy_ai::types::{InputContent, TextContent};
use pixy_core::extensions::codemode::{
    renderer::{RenderTheme, ResultRender, render_result_text},
    tool::{CodemodeNestedCall, CodemodeNestedCallStatus},
};

struct Plain;

impl RenderTheme for Plain {
    fn fg(&self, _color: &str, text: &str) -> String {
        text.to_owned()
    }
}

fn text(text: &str) -> InputContent {
    InputContent::Text(TextContent {
        text: text.to_owned(),
        text_signature: None,
    })
}

fn call(name: &str, args: &str, cost: Option<f64>, id: &str) -> CodemodeNestedCall {
    CodemodeNestedCall {
        id: id.to_owned(),
        name: name.to_owned(),
        args: args.to_owned(),
        status: CodemodeNestedCallStatus::Ok,
        duration_ms: Some(5.0),
        error: None,
        cost,
    }
}

fn render(content: Vec<InputContent>, calls: &[CodemodeNestedCall], is_error: bool) -> String {
    let result = AgentToolResult {
        content: Some(content),
        ..Default::default()
    };
    render_result_text(
        &result,
        &ResultRender {
            calls,
            expanded: true,
            is_partial: false,
            is_error,
            expand_hint: "",
            timer_text: None,
        },
        &Plain,
    )
}

const HEADER: &str = "Script completed\nWall time 0.1 seconds\nOutput:\n";

#[test]
fn hides_the_script_header_and_shows_the_output() {
    let rendered = render(
        vec![text(HEADER), text("hello")],
        &[call("read", "{\"path\":\"a\"}", None, "call/1")],
        false,
    );
    assert_eq!(rendered, "✓ read {\"path\":\"a\"} 5ms\n\nhello");
}

#[test]
fn shows_the_cost_of_model_calls_and_their_total() {
    let calls = [
        call(
            "models.classify",
            "scorer/judge",
            Some(0.000012936),
            "call/models.classify/1",
        ),
        call(
            "models.classify",
            "scorer/judge",
            Some(0.02),
            "call/models.classify/2",
        ),
        call(
            "models.classify",
            "scorer/judge",
            None,
            "call/models.classify/3",
        ),
    ];
    assert_eq!(
        render(vec![text(HEADER)], &calls, false),
        [
            "✓ models.classify scorer/judge 5ms $0.000013",
            "✓ models.classify scorer/judge 5ms $0.02",
            "✓ models.classify scorer/judge 5ms",
            "Model calls: $0.02",
        ]
        .join("\n")
    );
}

#[test]
fn shows_results_without_a_header_such_as_rejected_options() {
    assert_eq!(
        render(
            vec![text(
                "The @options line must be followed by JavaScript source"
            )],
            &[],
            true
        ),
        "The @options line must be followed by JavaScript source"
    );
}
