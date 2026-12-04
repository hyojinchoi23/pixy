use pixy_identity::{ENV_OFFLINE, ENV_PACKAGE_DIR};

use super::*;

#[test]
fn session_overrides_reach_product_options_and_child_snapshots() {
    let vars = [
        (ENV_OFFLINE.to_owned(), "yes".to_owned()),
        (ENV_PACKAGE_DIR.to_owned(), "/host-package".to_owned()),
    ];
    let lookup: HashMap<_, _> = vars.clone().into_iter().collect();
    let environment =
        SessionEnvironment::new("/work", "/home", move |name| lookup.get(name).cloned())
            .with_env_snapshot(vars);
    let host = Host::new(HostConfig::new(environment, "host-package".into()));
    let agent_dir = Path::new("/agent");
    let first = host.session_environment(
        Path::new("/work/first"),
        &HashMap::from([(ENV_OFFLINE.into(), "".into())]),
        agent_dir,
    );
    let second = host.session_environment(
        Path::new("/work/second"),
        &HashMap::from([(ENV_PACKAGE_DIR.into(), "/second-package".into())]),
        agent_dir,
    );

    assert!(!first.product_env().offline().is_non_empty());
    assert!(first.product_env().offline().is_present());
    assert!(second.product_env().offline().is_enabled());
    assert_eq!(
        first.product_env().package_dir().as_deref(),
        Some("/host-package")
    );
    assert_eq!(
        second.product_env().package_dir().as_deref(),
        Some("/second-package")
    );
    for session in [first, second] {
        let snapshot: HashMap<_, _> = session.env_snapshot().unwrap().into_iter().collect();
        assert_eq!(snapshot.get(ENV_OFFLINE).cloned(), session.env(ENV_OFFLINE));
        assert_eq!(
            snapshot.get(ENV_PACKAGE_DIR).cloned(),
            session.product_env().package_dir()
        );
    }
}
