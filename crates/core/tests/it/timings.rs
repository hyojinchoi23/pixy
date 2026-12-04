use pixy_core::core::{
    session_environment::SessionEnvironment,
    timings::{TimingLabel, Timings},
};
use pixy_identity::ENV_TIMING;

#[test]
fn prints_each_namespace_with_its_total_only_when_enabled() {
    assert!(Timings::new(false).render().is_none());

    let environment = SessionEnvironment::new("/", "/", |name| {
        (name == ENV_TIMING).then(|| "1".to_owned())
    });
    let timings = Timings::from_environment(&environment);
    timings.reset(TimingLabel::Main);
    timings.time("parseArgs", TimingLabel::Main);
    timings.time("createSessionManager", TimingLabel::Main);
    let report = timings.render().expect("report");
    let lines: Vec<&str> = report.split('\n').collect();

    assert_eq!(lines[0], "");
    assert_eq!(lines[1], "--- Startup Timings: main ---");
    assert!(lines[2].starts_with("  parseArgs: ") && lines[2].ends_with("ms"));
    assert!(lines[3].starts_with("  createSessionManager: "));
    assert!(lines[4].starts_with("  TOTAL: "));
    assert_eq!(lines[5], "-".repeat("Startup Timings: main".len() + 8));
}
