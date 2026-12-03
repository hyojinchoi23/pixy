use std::time::Instant;

use parking_lot::Mutex;

use super::session_environment::SessionEnvironment;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimingLabel {
    Main,
    Extensions,
}

impl TimingLabel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Extensions => "extensions",
        }
    }
}

struct TimingNamespace {
    label: TimingLabel,
    timings: Vec<(String, u128)>,
    last_time: Instant,
}

/// Startup timing instrumentation, enabled with `PI_TIMING=1`. One instance per run.
pub struct Timings {
    enabled: bool,
    namespaces: Mutex<Vec<TimingNamespace>>,
}

impl Timings {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            namespaces: Mutex::new(Vec::new()),
        }
    }

    pub fn from_environment(environment: &SessionEnvironment) -> Self {
        Self::new(environment.env("PI_TIMING").as_deref() == Some("1"))
    }

    pub fn reset(&self, namespace: TimingLabel) {
        if !self.enabled {
            return;
        }
        let mut namespaces = self.namespaces.lock();
        let fresh = TimingNamespace {
            label: namespace,
            timings: Vec::new(),
            last_time: Instant::now(),
        };
        match namespaces.iter_mut().find(|entry| entry.label == namespace) {
            Some(entry) => *entry = fresh,
            None => namespaces.push(fresh),
        }
    }

    pub fn time(&self, label: &str, namespace: TimingLabel) {
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        let mut namespaces = self.namespaces.lock();
        if !namespaces.iter().any(|entry| entry.label == namespace) {
            namespaces.push(TimingNamespace {
                label: namespace,
                timings: Vec::new(),
                last_time: now,
            });
        }
        if let Some(entry) = namespaces.iter_mut().find(|entry| entry.label == namespace) {
            let elapsed = now.duration_since(entry.last_time).as_millis();
            entry.timings.push((label.to_owned(), elapsed));
            entry.last_time = now;
        }
    }

    /// The report `printTimings` writes to stderr, or `None` when timing is off or empty.
    pub fn render(&self) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let mut out = String::new();
        for namespace in self.namespaces.lock().iter() {
            if namespace.timings.is_empty() {
                continue;
            }
            let title = format!("Startup Timings: {}", namespace.label.as_str());
            out.push_str(&format!("\n--- {title} ---\n"));
            for (label, ms) in &namespace.timings {
                out.push_str(&format!("  {label}: {ms}ms\n"));
            }
            let total: u128 = namespace.timings.iter().map(|(_, ms)| ms).sum();
            out.push_str(&format!("  TOTAL: {total}ms\n"));
            out.push_str(&format!("{}\n\n", "-".repeat(title.chars().count() + 8)));
        }
        (!out.is_empty()).then_some(out)
    }
}
