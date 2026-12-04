use std::{fs, path::PathBuf, sync::Arc};

use pixy_core::{
    config::{AppConfig, CONFIG_DIR_NAME},
    core::{
        extensions::{
            ExtensionFuture, ExtensionMode, ExtensionUIContext, ProjectTrustContext, UiRequest,
            UiResponse,
        },
        project_trust::{
            DefaultProjectTrust, ResolveProjectTrustedOptions, resolve_project_trusted,
        },
        session_environment::SessionEnvironment,
        trust_manager::{
            ProjectTrustStore, has_trust_requiring_project_resources,
            has_trust_requiring_project_resources_on,
        },
    },
};
use tempfile::TempDir;

struct Fx {
    _dir: TempDir,
    temp: PathBuf,
    agent: PathBuf,
    cwd: PathBuf,
    environment: SessionEnvironment,
}

impl Fx {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let temp = dir.path().to_owned();
        let agent = temp.join("agent");
        let cwd = temp.join("project");
        fs::create_dir_all(&agent).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let environment = SessionEnvironment::new(&cwd, &temp, |_| None)
            .with_app_config(AppConfig::from_package_json("{}").unwrap());
        Self {
            _dir: dir,
            temp,
            agent,
            cwd,
            environment,
        }
    }

    fn store(&self) -> ProjectTrustStore {
        ProjectTrustStore::new(&self.environment, &self.agent)
    }
}

#[test]
fn stores_decisions_and_inherits_from_parent_directories() {
    let fx = Fx::new();
    let store = fx.store();
    let parent = fx.temp.join("trusted-parent");
    let child = parent.join("project");
    fs::create_dir_all(&child).unwrap();

    assert_eq!(store.get(&child).unwrap(), None);
    store.set(&parent, Some(true)).unwrap();
    assert_eq!(store.get(&child).unwrap(), Some(true));
    store.set(&child, Some(false)).unwrap();
    assert_eq!(store.get(&child).unwrap(), Some(false));
    store.set(&child, None).unwrap();
    assert_eq!(store.get(&child).unwrap(), Some(true));
}

#[test]
fn detects_trust_requiring_project_resources() {
    let fx = Fx::new();
    let check =
        |path: &std::path::Path| has_trust_requiring_project_resources(&fx.environment, path);
    fs::create_dir_all(fx.temp.join(CONFIG_DIR_NAME).join("agent")).unwrap();
    fs::create_dir_all(fx.temp.join(".agents").join("skills")).unwrap();
    assert!(!check(&fx.temp));
    assert!(!check(&fx.cwd));

    fs::write(fx.temp.join(CONFIG_DIR_NAME).join("settings.json"), "{}").unwrap();
    assert!(check(&fx.temp));
    fs::remove_file(fx.temp.join(CONFIG_DIR_NAME).join("settings.json")).unwrap();

    fs::create_dir_all(fx.cwd.join(CONFIG_DIR_NAME)).unwrap();
    fs::write(fx.cwd.join(CONFIG_DIR_NAME).join("settings.json"), "{}").unwrap();
    assert!(check(&fx.cwd));

    fs::remove_dir_all(fx.cwd.join(CONFIG_DIR_NAME)).unwrap();
    fs::create_dir_all(fx.cwd.join(".agents").join("skills")).unwrap();
    assert!(check(&fx.cwd));
}

#[test]
fn rejects_a_trust_store_with_invalid_values_and_keeps_entries_sorted() {
    let fx = Fx::new();
    let store = fx.store();
    let second = fx.temp.join("b-project");
    let first = fx.temp.join("a-project");
    fs::create_dir_all(&second).unwrap();
    fs::create_dir_all(&first).unwrap();
    store.set(&second, Some(true)).unwrap();
    store.set(&first, Some(false)).unwrap();
    let text = fs::read_to_string(fx.agent.join("trust.json")).unwrap();
    let keys: Vec<_> = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&text)
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);
    fs::write(fx.agent.join("trust.json"), "{\"x\": \"yes\"}").unwrap();
    let error = store.get(&first).unwrap_err();
    assert!(error.to_string().contains("must be true, false, or null"));
}

#[tokio::test]
async fn resolve_project_trusted_honors_the_saved_decision_before_auto_trust() {
    let fx = Fx::new();
    fs::write(fx.cwd.join("AGENTS.md"), "# untrusted\n").unwrap();
    let store = fx.store();
    let resolve = || async {
        resolve_project_trusted(ResolveProjectTrustedOptions {
            environment: &fx.environment,
            cwd: fx.cwd.clone(),
            trust_store: &store,
            trust_override: None,
            default_project_trust: None,
            runner: None,
            project_trust_context: ProjectTrustContext {
                cwd: fx.cwd.clone(),
                mode: ExtensionMode::Print,
                ui: None,
            },
            on_extension_error: None,
        })
        .await
        .unwrap()
    };
    assert!(resolve().await);
    store.set(&fx.cwd, Some(false)).unwrap();
    assert!(!resolve().await);
    store.set(&fx.cwd, Some(true)).unwrap();
    assert!(resolve().await);
}

#[tokio::test]
async fn two_trust_stores_in_separate_environments_do_not_share_decisions() {
    let first = Fx::new();
    let second = Fx::new();
    first.store().set(&first.cwd, Some(false)).unwrap();
    assert_eq!(first.store().get(&first.cwd).unwrap(), Some(false));
    assert_eq!(second.store().get(&second.cwd).unwrap(), None);
}

#[test]
fn ignores_the_user_agents_skills_dir_when_home_differs_only_by_case_on_windows() {
    let fx = Fx::new();
    let mixed_case_home = fx.temp.join("Home");
    let project = mixed_case_home.join("project");
    fs::create_dir_all(mixed_case_home.join(".agents").join("skills")).unwrap();
    fs::create_dir_all(&project).unwrap();
    let lower_home = PathBuf::from(mixed_case_home.to_string_lossy().to_lowercase());
    let environment = SessionEnvironment::new(&project, &lower_home, |_| None)
        .with_app_config(AppConfig::from_package_json("{}").unwrap());

    assert!(!has_trust_requiring_project_resources_on(
        &environment,
        &project,
        true,
    ));
}

#[test]
fn matches_saved_decisions_regardless_of_casing_on_windows() {
    let fx = Fx::new();
    let project = fx.temp.join("Project-Mixed");
    fs::create_dir_all(&project).unwrap();
    let lower = PathBuf::from(project.to_string_lossy().to_lowercase());
    fx.store().set(&project, Some(true)).unwrap();
    let store = ProjectTrustStore::new_on(&fx.environment, &fx.agent, true);

    assert_eq!(store.get(&lower).unwrap(), Some(true));
    store.set(&lower, Some(false)).unwrap();
    let saved: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&fs::read_to_string(fx.agent.join("trust.json")).unwrap()).unwrap();
    assert_eq!(
        saved.values().cloned().collect::<Vec<_>>(),
        vec![serde_json::Value::Bool(false)]
    );
    assert_eq!(store.get(&project).unwrap(), Some(false));
}

struct TrustReply(&'static str);

impl ExtensionUIContext for TrustReply {
    fn prompt(&self, request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
        Box::pin(async move {
            let UiRequest::Select { title, options, .. } = request else {
                panic!("expected a selection");
            };
            assert!(title.starts_with("Trust project folder?\n"));
            assert_eq!(options.first().map(String::as_str), Some("Trust"));
            assert!(options.ends_with(&[
                "Trust (this session only)".to_owned(),
                "Do not trust".to_owned(),
                "Do not trust (this session only)".to_owned(),
            ]));
            Ok(UiResponse::Text(self.0.to_owned()))
        })
    }
}

#[tokio::test]
async fn trust_prompt_resolves_and_remembers_the_selected_wire_label() {
    for (label, trusted, saved) in [
        ("Trust", true, Some(true)),
        ("Trust (this session only)", true, None),
        ("Do not trust", false, Some(false)),
        ("Do not trust (this session only)", false, None),
        ("unknown", false, None),
    ] {
        let fx = Fx::new();
        fs::create_dir_all(fx.cwd.join(CONFIG_DIR_NAME)).unwrap();
        fs::write(fx.cwd.join(CONFIG_DIR_NAME).join("settings.json"), "{}").unwrap();
        let store = fx.store();
        let selected = resolve_project_trusted(ResolveProjectTrustedOptions {
            environment: &fx.environment,
            cwd: fx.cwd.clone(),
            trust_store: &store,
            trust_override: None,
            default_project_trust: Some(DefaultProjectTrust::Ask),
            runner: None,
            project_trust_context: ProjectTrustContext {
                cwd: fx.cwd.clone(),
                mode: ExtensionMode::Rpc,
                ui: Some(Arc::new(TrustReply(label))),
            },
            on_extension_error: None,
        })
        .await
        .unwrap();
        assert_eq!(selected, trusted);
        assert_eq!(store.get(&fx.cwd).unwrap(), saved);
    }
}
