use pixy_core::core::agent_session::{ExtensionBindings, PromptOptions};

use crate::{
    runtime_support::{RuntimeFixture, RuntimeSetup, create_runtime_fixture},
    session_support::role_of,
};

async fn fixture(in_memory: bool) -> RuntimeFixture {
    let fixture = create_runtime_fixture(RuntimeSetup {
        in_memory,
        ..Default::default()
    })
    .await;
    fixture
        .runtime
        .session()
        .bind_extensions(ExtensionBindings::default())
        .await;
    fixture
}

async fn say(fixture: &RuntimeFixture, text: &str) {
    let session = fixture.runtime.session();
    session
        .prompt(text, PromptOptions::default())
        .await
        .unwrap();
    session.wait_for_idle().await;
}

fn roles(fixture: &RuntimeFixture) -> Vec<String> {
    fixture
        .runtime
        .session()
        .messages()
        .iter()
        .map(role_of)
        .collect()
}

#[tokio::test]
async fn should_allow_forking_from_single_message() {
    let fixture = fixture(false).await;
    say(&fixture, "Say hello").await;

    let user_messages = fixture.runtime.session().get_user_messages_for_forking();
    assert_eq!(user_messages.len(), 1);
    assert_eq!(user_messages[0].1, "Say hello");

    let result = fixture
        .runtime
        .fork(&user_messages[0].0, None)
        .await
        .unwrap();
    assert!(!result.cancelled);
    assert_eq!(result.selected_text.as_deref(), Some("Say hello"));

    let session = fixture.runtime.session();
    assert_eq!(roles(&fixture), ["system"]);
    assert!(session.session_file().is_some());
    assert!(!session.session_file().unwrap().exists());
}

#[tokio::test]
async fn should_support_in_memory_forking_in_no_session_mode() {
    let fixture = fixture(true).await;
    assert_eq!(fixture.runtime.session().session_file(), None);
    say(&fixture, "Say hi").await;

    let user_messages = fixture.runtime.session().get_user_messages_for_forking();
    assert_eq!(user_messages.len(), 1);
    assert!(!fixture.runtime.session().messages().is_empty());

    let result = fixture
        .runtime
        .fork(&user_messages[0].0, None)
        .await
        .unwrap();
    assert!(!result.cancelled);
    assert_eq!(result.selected_text.as_deref(), Some("Say hi"));

    assert_eq!(roles(&fixture), ["system"]);
    assert_eq!(fixture.runtime.session().session_file(), None);
}

#[tokio::test]
async fn should_fork_from_middle_of_conversation() {
    let fixture = fixture(false).await;
    say(&fixture, "Say one").await;
    say(&fixture, "Say two").await;
    say(&fixture, "Say three").await;

    let user_messages = fixture.runtime.session().get_user_messages_for_forking();
    assert_eq!(user_messages.len(), 3);

    let result = fixture
        .runtime
        .fork(&user_messages[1].0, None)
        .await
        .unwrap();
    assert!(!result.cancelled);
    assert_eq!(result.selected_text.as_deref(), Some("Say two"));

    assert_eq!(roles(&fixture), ["system", "user", "assistant"]);
}
