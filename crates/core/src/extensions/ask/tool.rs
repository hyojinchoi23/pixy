use std::sync::Arc;

use pixy_agent::types::AgentToolResult;
use pixy_ai::types::{InputContent, TextContent, Tool};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::core::{
    extensions::{
        AskAnswer, AskQuestion, ExtensionResult, ToolDefinition, ToolExposure, ToolOptions,
    },
    tools::{abortable, throw_if_aborted},
};

pub(super) fn create_ask_tool_definition() -> ToolDefinition {
    let mut definition = ToolDefinition::new(
        Tool {
            name: "ask".to_owned(),
            description: "Ask the user when the request is ambiguous or a decision only they can make blocks progress. Do not ask for information you can find yourself. When choices are known, offer options and mark one recommended. Put related questions in one call.".to_owned(),
            parameters: schema(),
            constrained_sampling: None,
        },
        "ask",
        Arc::new(|(execution, ctx)| {
            Box::pin(async move {
                let original = execution.args.get("questions").ok_or("questions is required")?;
                let questions = Vec::<AskQuestion>::deserialize(original)
                    .map_err(|error| format!("Invalid questions: {error}"))?;
                validate_questions(&questions)?;

                let signal = execution.signal.as_ref();
                let answers = abortable(signal, async {
                    let response = ctx
                        .session
                        .ui()?
                        .ask(questions.clone(), execution.signal.clone())
                        .await;
                    throw_if_aborted(signal)?;
                    response
                })
                .await?;
                let (content, details) = match answers {
                    Some(answers) => (
                        render_answers(&questions, &answers)?,
                        json!({"questions": original, "answers": answers}),
                    ),
                    None => (
                        vec![text("The user deferred these questions without answering. Do not decide them yourself. Continue only with work that does not depend on these answers, and ask again when it matters. If no independent work is left, stop and ask the user in plain text how they want to proceed.".to_owned())],
                        json!({"questions": original, "cancelled": true}),
                    ),
                };
                Ok(AgentToolResult {
                    content: Some(content),
                    details: Some(details),
                    ..Default::default()
                })
            })
        }),
    );
    definition.options = ToolOptions {
        prompt_snippet: Some("Ask the user to clarify or make a blocking decision".to_owned()),
        exposure: ToolExposure::ModelOnly,
        default_active: Some(true),
        requires_ui: true,
        ..Default::default()
    };
    definition
}

fn schema() -> Value {
    json!({
        "type": "object",
        "required": ["questions"],
        "properties": {
            "questions": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "required": ["question"],
                    "properties": {
                        "question": {"type": "string"},
                        "options": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "required": ["label"],
                                "properties": {
                                    "label": {"type": "string"},
                                    "description": {"type": "string"},
                                    "recommended": {"type": "boolean"}
                                }
                            }
                        },
                        "multiple": {"type": "boolean"}
                    }
                }
            }
        }
    })
}

fn validate_questions(questions: &[AskQuestion]) -> ExtensionResult<()> {
    if questions.is_empty() {
        return Err("questions must not be empty".to_owned());
    }
    for (index, question) in questions.iter().enumerate() {
        if question.question.trim().is_empty() {
            return Err(format!("questions[{index}].question must not be blank"));
        }
        for (option_index, option) in question.options.iter().enumerate() {
            if option.label.trim().is_empty() {
                return Err(format!(
                    "questions[{index}].options[{option_index}].label must not be blank"
                ));
            }
        }
        if question
            .options
            .iter()
            .filter(|option| option.recommended)
            .count()
            > 1
        {
            return Err(format!(
                "questions[{index}] has more than one recommended option"
            ));
        }
    }
    Ok(())
}

fn render_answers(
    questions: &[AskQuestion],
    answers: &[AskAnswer],
) -> ExtensionResult<Vec<InputContent>> {
    if answers.len() != questions.len() {
        return Err("The UI must return one answer per question".to_owned());
    }
    questions
        .iter()
        .zip(answers)
        .enumerate()
        .map(|(index, (question, answer))| {
            if !answer.fits(question) {
                return Err(format!(
                    "The UI returned an answer that does not fit questions[{index}]"
                ));
            }
            let mut block = format!("Question: {}", question.question);
            if !answer.picked.is_empty() {
                let labels: Vec<_> = answer
                    .picked
                    .iter()
                    .map(|&picked| question.options[picked].label.as_str())
                    .collect();
                block.push_str("\nAnswer: ");
                block.push_str(&labels.join(", "));
            }
            if let Some(written) = answer
                .text
                .as_deref()
                .filter(|text| !text.trim().is_empty())
            {
                block.push_str("\nWritten answer: ");
                block.push_str(written);
            }
            Ok(text(block))
        })
        .collect()
}

fn text(text: String) -> InputContent {
    InputContent::Text(TextContent {
        text,
        text_signature: None,
    })
}
