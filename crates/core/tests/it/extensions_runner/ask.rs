use std::{collections::VecDeque, sync::Arc, time::Duration};

use parking_lot::Mutex;
use pixy_core::core::extensions::{
    AskAnswer, AskOption, AskQuestion, ExtensionFuture, ExtensionMode, ExtensionUIContext,
    UiPromptEndEvent, UiPromptStartEvent, UiRequest, UiResponse,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

struct Prompts {
    requests: Mutex<Vec<UiRequest>>,
    replies: Mutex<VecDeque<UiResponse>>,
}

impl Prompts {
    fn new<const N: usize>(replies: [UiResponse; N]) -> Self {
        Self {
            requests: Mutex::default(),
            replies: Mutex::new(replies.into()),
        }
    }
}

impl ExtensionUIContext for Prompts {
    fn prompt(&self, request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
        Box::pin(async move {
            self.requests.lock().push(request);
            Ok(self.replies.lock().pop_front().expect("unexpected prompt"))
        })
    }
}

fn with_options(multiple: bool) -> AskQuestion {
    AskQuestion {
        question: "Which color?".into(),
        options: vec![
            AskOption {
                label: "Blue".into(),
                description: Some("Cool".into()),
                recommended: true,
            },
            AskOption {
                label: "Red".into(),
                description: None,
                recommended: false,
            },
        ],
        multiple,
    }
}

fn free_text(question: &str) -> AskQuestion {
    AskQuestion {
        question: question.into(),
        options: vec![],
        multiple: false,
    }
}

#[tokio::test]
async fn ask_fallback_selects_an_option_or_opens_input_for_a_custom_answer() {
    let ui = Prompts::new([
        UiResponse::Text("2. Red".into()),
        UiResponse::Text("3. Type an answer".into()),
        UiResponse::Text("Green".into()),
    ]);
    let signal = CancellationToken::new();
    let answers = ui
        .ask(
            vec![with_options(false), with_options(false)],
            Some(signal.clone()),
        )
        .await
        .unwrap();

    assert_eq!(
        answers,
        Some(vec![
            AskAnswer {
                picked: vec![1],
                text: None,
            },
            AskAnswer {
                picked: vec![],
                text: Some("Green".into()),
            },
        ])
    );
    let requests = ui.requests.lock();
    let [first, second, UiRequest::Input { title, dialog, .. }] = requests.as_slice() else {
        panic!("expected two selects and an input");
    };
    assert_eq!(title, "Which color?");
    dialog.signal.as_ref().unwrap().cancel();
    assert!(signal.is_cancelled());
    for request in [first, second] {
        let UiRequest::Select {
            title,
            options,
            dialog,
        } = request
        else {
            panic!("expected a select");
        };
        assert_eq!(title, "Which color?");
        assert_eq!(
            options,
            &[
                "1. Blue - Cool (recommended)",
                "2. Red",
                "3. Type an answer"
            ]
        );
        assert!(dialog.signal.as_ref().unwrap().is_cancelled());
    }
}

#[tokio::test]
async fn ask_fallback_reads_multiple_numbers_in_order_or_keeps_the_whole_text() {
    let ui = Prompts::new([
        UiResponse::Text("2, 1, 2".into()),
        UiResponse::Text("1, 3".into()),
    ]);
    let answers = ui
        .ask(vec![with_options(true), with_options(true)], None)
        .await
        .unwrap();

    assert_eq!(
        answers,
        Some(vec![
            AskAnswer {
                picked: vec![1, 0],
                text: None,
            },
            AskAnswer {
                picked: vec![],
                text: Some("1, 3".into()),
            },
        ])
    );
    let requests = ui.requests.lock();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        let UiRequest::Input { title, .. } = request else {
            panic!("expected a single input per question");
        };
        assert_eq!(
            title,
            "Which color?\n1. Blue - Cool (recommended)\n2. Red\nEnter numbers separated by commas or type an answer."
        );
    }
}

#[tokio::test]
async fn ask_fallback_uses_plain_input_without_options() {
    let ui = Prompts::new([UiResponse::Text("1".into())]);
    let answers = ui.ask(vec![free_text("How many?")], None).await.unwrap();

    assert_eq!(
        answers,
        Some(vec![AskAnswer {
            picked: vec![],
            text: Some("1".into()),
        }])
    );
    let requests = ui.requests.lock();
    let [UiRequest::Input { title, .. }] = requests.as_slice() else {
        panic!("expected one input");
    };
    assert_eq!(title, "How many?");
}

#[tokio::test]
async fn ask_fallback_discards_partial_answers_when_declined() {
    let ui = Prompts::new([UiResponse::Text("first".into()), UiResponse::None]);
    let questions = vec![
        free_text("First?"),
        with_options(false),
        free_text("Should not be asked"),
    ];

    assert_eq!(ui.ask(questions, None).await.unwrap(), None);
    assert_eq!(ui.requests.lock().len(), 2);
}

#[tokio::test]
async fn bound_ask_notifies_observers_once_around_all_fallback_prompts() {
    struct WaitingUi(mpsc::UnboundedSender<oneshot::Sender<&'static str>>);

    impl ExtensionUIContext for WaitingUi {
        fn prompt(&self, _request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
            Box::pin(async move {
                let (reply, answer) = oneshot::channel();
                self.0.send(reply).unwrap();
                Ok(UiResponse::Text(answer.await.unwrap().into()))
            })
        }
    }

    let runner = super::runner();
    let (prompts, mut opened) = mpsc::unbounded_channel();
    runner.set_ui_context(Some(Arc::new(WaitingUi(prompts))), ExtensionMode::Rpc);
    let (events, mut observed) = mpsc::unbounded_channel();
    runner
        .register_extension("ui-observers", |api| {
            let start = events.clone();
            api.on_sync::<UiPromptStartEvent>(move |_, _| {
                start.send("start").unwrap();
                Ok(None)
            })?;
            api.on_sync::<UiPromptEndEvent>(move |_, _| {
                events.send("end").unwrap();
                Ok(None)
            })?;
            Ok(())
        })
        .unwrap();

    let ui = runner.get_ui_context();
    let wait = Duration::from_secs(1);
    let ask = tokio::spawn(async move {
        ui.ask(vec![free_text("First?"), free_text("Second?")], None)
            .await
    });
    let first = timeout(wait, opened.recv()).await.unwrap().unwrap();
    assert_eq!(timeout(wait, observed.recv()).await.unwrap(), Some("start"));
    first.send("one").unwrap();
    let second = timeout(wait, opened.recv()).await.unwrap().unwrap();
    assert!(observed.try_recv().is_err());
    second.send("two").unwrap();
    assert_eq!(ask.await.unwrap().unwrap().unwrap().len(), 2);
    assert_eq!(timeout(wait, observed.recv()).await.unwrap(), Some("end"));
    assert!(observed.try_recv().is_err());
}
